//! The footer's device picker: the popover that opens from the output or MIDI
//! chip, its tabs and rows, and the keys and clicks that choose an audio output
//! or input, tick MIDI ports, step the MIDI clock or copy a port or gamepad
//! name. It also holds the facts the footer and devices panel show: the chosen
//! and resting device names, input channels and lag, the latency report, device
//! activity lights, MIDI enablement kept in step with the engine, orbit routing
//! chips and the drag-to-set master volume bar.

use super::*;

/// How long a device's light stays on after it last did something.
pub(super) const ACTIVITY_LIGHT_MILLIS: u64 = 250;

/// The input peak that counts as the device doing something. Low enough
/// for a quiet room to register, which is why the light has to be held:
/// a live microphone crosses this several times a second and the chip
/// strobed at the frame rate.
pub(super) const INPUT_LIGHT_PEAK: f32 = 0.02;

fn midi_offset_step_key(code: KeyCode) -> Option<i32> {
    match code {
        KeyCode::Char('-') => Some(-1),
        KeyCode::Char('+' | '=') => Some(1),
        KeyCode::Char('_' | '[' | '{') => Some(-5),
        KeyCode::Char(']' | '}') => Some(5),
        _ => None,
    }
}

fn midi_offset_word(ms: i32) -> &'static str {
    match ms.cmp(&0) {
        std::cmp::Ordering::Less => "earlier",
        std::cmp::Ordering::Greater => "later",
        std::cmp::Ordering::Equal => "aligned",
    }
}

impl App {
    /// How many rows the device panel lists on a tab.
    ///
    /// The MIDI tab counts the rows [`Self::midi_rows`] gives it, so the
    /// panel that is drawn and the panel that is clicked agree about where a
    /// row is - including in a pinned frame, where those rows are empty.
    pub(super) fn panel_row_count(&self, kind: DeviceKind) -> usize {
        if kind == DeviceKind::Midi {
            self.midi_rows().len() + super::super::devices::MIDI_EXTRA_ROWS
        } else {
            self.devices.inventory().row_count(kind)
        }
    }

    /// Bring the MIDI gate up to date with the ports the host reports.
    ///
    /// On the first scan it is resolved: the preferences are read, and a
    /// studio that has never said takes every port present as enabled. That
    /// answer is written back straight away, so the next launch reads a list
    /// that says so rather than repeating the guess against whatever happens
    /// to be plugged in then - which would silently enable a device that was
    /// only connected later, the exact thing off-by-default is for.
    ///
    /// On every later scan only the host's lists are refreshed. What is
    /// ticked is kept by name, so a synth unplugged and plugged back in
    /// returns with its box still ticked.
    pub(super) fn sync_midi_enablement(&mut self) {
        // A pinned frame stands in for the host: resolving the gate against
        // the runner's own ports would write the runner's hardware into the
        // preferences under test, and make a test pass on one desk and fail
        // on the next.
        if !self.devices.has_scanned() || self.pinned_frame_inputs() {
            return;
        }
        let inventory = self.devices.inventory();
        let prefs = &self.prefs;
        let enabled = self.midi_enabled.get_or_insert_with(|| {
            use super::super::devices::MidiEnablement;
            let outputs = prefs.midi_out_enabled.as_deref();
            let inputs = prefs.midi_in_enabled.as_deref();
            let kept_outputs = outputs.zip(prefs.midi_out_off.as_deref());
            let kept_inputs = inputs.zip(prefs.midi_in_off.as_deref());
            match (kept_outputs, kept_inputs) {
                (Some(outputs), Some(inputs)) => MidiEnablement::restore(outputs, inputs),
                _ => MidiEnablement::from_prefs(outputs, inputs, inventory),
            }
        });
        let moved = enabled.refresh_present(inventory);
        self.keep_midi_enablement();
        self.follow_moved_ports(&moved);
    }

    /// Write the gate to the preferences when it differs from them.
    fn keep_midi_enablement(&mut self) {
        let Some(enabled) = self.midi_enabled.as_ref() else {
            return;
        };
        let prefs = &mut self.prefs;
        let mut changed = false;
        for (kept, names) in [
            (
                &mut prefs.midi_out_enabled,
                enabled.kept(MidiDirection::Out),
            ),
            (&mut prefs.midi_in_enabled, enabled.kept(MidiDirection::In)),
            (
                &mut prefs.midi_out_off,
                enabled.kept_off(MidiDirection::Out),
            ),
            (&mut prefs.midi_in_off, enabled.kept_off(MidiDirection::In)),
        ] {
            changed |= kept.as_ref() != Some(&names);
            *kept = Some(names);
        }
        if changed {
            self.save_prefs_soon();
        }
    }

    /// Keep the offsets and the clocks on the ports that moved.
    fn follow_moved_ports(&mut self, moved: &super::super::devices::MovedPorts) {
        let settings = &mut self.ui_settings;
        for (old, new) in &moved.outputs {
            settings.midi_offsets.rename_port(old, new);
        }
        for (clock, moves) in [
            (&mut settings.clock_out, &moved.outputs),
            (&mut settings.clock_in, &moved.inputs),
        ] {
            if let Some((_, new)) = moves.iter().find(|(old, _)| clock.as_ref() == Some(old)) {
                *clock = Some(new.clone());
            }
        }
        if !moved.outputs.is_empty() || !moved.inputs.is_empty() {
            self.prefs.set_ui_settings(&self.ui_settings);
            self.save_prefs_soon();
        }
    }

    /// Tell the engine, when what it was last told is out of date.
    pub(super) fn push_midi_enablement(&mut self) {
        let Some(enabled) = self.midi_enabled.as_ref() else {
            return;
        };
        if self.applied_midi_enabled.as_ref() == Some(enabled) {
            return;
        }
        let enabled = enabled.clone();
        if self.worker.try_midi_enablement(enabled.clone()) {
            self.applied_midi_enabled = Some(enabled);
        }
    }

    pub(super) fn push_midi_offsets(&mut self) {
        let offsets = self.ui_settings.midi_offsets.clamped();
        if self.applied_midi_offsets != offsets && self.worker.try_midi_offsets(offsets.clone()) {
            self.applied_midi_offsets = offsets;
        }
    }

    /// Tell the engine the clock ports, when what it last took is out of
    /// date. A port counts as told only once its send went through, so a
    /// send the full queue refuses is asked again on the next turn.
    pub(super) fn push_clock_ports(&mut self) {
        if self.applied_clock.0 != self.ui_settings.clock_out
            && self
                .worker
                .try_clock_out(self.ui_settings.clock_out.clone())
        {
            self.applied_clock.0 = self.ui_settings.clock_out.clone();
        }
        if self.applied_clock.1 != self.ui_settings.clock_in
            && self.worker.try_clock_in(self.ui_settings.clock_in.clone())
        {
            self.applied_clock.1 = self.ui_settings.clock_in.clone();
            // The engine leaves the Link session for a clock in.
            if self.applied_clock.1.is_some() {
                self.link = LinkFollow::Off;
            }
        }
    }

    /// The ports of one family, as the last probe saw them. The dock
    /// refreshes on its own cadence, so this is whatever is plugged in
    /// now rather than whatever was there at launch.
    pub(super) fn midi_port_names(&self, direction: MidiDirection) -> Vec<String> {
        self.devices
            .inventory()
            .midi_ports(direction)
            .iter()
            .map(|entry| entry.name.clone())
            .collect()
    }

    /// The input `s("in")` is meant to play: the one chosen in the devices
    /// dock and remembered, or the one the command line named; none by
    /// default, and none is no input at all.
    fn chosen_input(&self) -> Option<&str> {
        self.prefs
            .audio_input
            .as_deref()
            .or(self.options.input.as_deref())
    }

    /// Whether an input is chosen or still open: the mixer shows its
    /// strip only then.
    pub(super) fn input_chosen(&self) -> bool {
        self.chosen_input().is_some()
            || self
                .snapshot
                .as_ref()
                .is_some_and(|snapshot| snapshot.input_device.is_some())
    }

    /// How many channels the open audio input has, from the last snapshot;
    /// none open, none.
    pub(super) fn input_channels(&self) -> usize {
        self.snapshot
            .as_ref()
            .map_or(0, |snapshot| snapshot.input_channels)
    }

    /// What the footer names while no stream is open: the output the last
    /// play used or the one picked since, else the one the studio was
    /// started on, else the host's default.
    ///
    /// "No output" is for the one case it describes - playing with nothing
    /// open. While stopped it would read as a fault, when it only means
    /// that nothing has asked for the device yet.
    pub(super) fn resting_output_name(&self) -> Option<String> {
        if self.is_playing() {
            return None;
        }
        let chosen = self
            .resting_output
            .as_deref()
            .or(self.options.output.as_deref());
        // `silent` is the choice of no device at all, and "no output" is
        // exactly what it is.
        if chosen == Some(rustel_audio::SILENT_OUTPUT_NAME) {
            return None;
        }
        chosen
            .map(|name| self.device_name_for(name, false))
            .or_else(|| {
                self.devices
                    .inventory()
                    .audio_outputs
                    .iter()
                    .find(|entry| entry.is_default)
                    .map(|entry| entry.name.clone())
            })
    }

    /// What a musician calls the device the engine named, when the list
    /// still has it: the friendly name for a backend handle.
    pub(super) fn device_name_for(&self, reported: &str, input: bool) -> String {
        let inventory = self.devices.inventory();
        let entries = if input {
            &inventory.audio_inputs
        } else {
            &inventory.audio_outputs
        };
        entries
            .iter()
            .find(|entry| entry.is_named(Some(reported)))
            .map_or_else(|| reported.to_owned(), |entry| entry.name.clone())
    }

    /// Where the input's readers actually sit behind its writer, from the
    /// last snapshot; none open, nought.
    fn input_lag_frames(&self) -> u64 {
        self.snapshot
            .as_ref()
            .map_or(0, |snapshot| snapshot.input_lag_frames)
    }

    /// What the open stream costs, end to end.
    ///
    /// Three numbers that lived in three places and appeared in none: the
    /// device's own buffer, the master limiter's runway, and the input lag
    /// being paid. Only this side knows all three.
    pub(super) fn latency_report(&self) -> Option<super::super::devices::LatencyReport> {
        let device = self.snapshot.as_ref()?.device.as_ref()?;
        let output = device.audio.output();
        Some(super::super::devices::LatencyReport::for_output(
            output,
            // Off is nought: a limiter that is not running holds nothing
            // back, so it costs nothing to wait for. On, it is what the
            // runway comes to at this rate - the character's milliseconds
            // are what it asks for, and the ring can hand it less.
            self.worker.master().limiter().map_or(0.0, |settings| {
                settings
                    .character
                    .lookahead_millis_at(output.sample_rate_hz())
            }),
            // Only when an input is actually open: an unopened input pays
            // nothing. What is paid is where the reader actually sits,
            // which sizes itself to the driver - there is no setting to
            // report instead.
            self.input_chosen().then(|| self.input_lag_frames()),
        ))
    }

    /// The input `s("in")` plays is remembered, so a set that listens opens
    /// listening. See `StudioPrefs::audio_input` for why the output is not.
    pub(super) fn remember_audio_input(&mut self, name: Option<&str>) {
        let remembered = name.map(str::to_owned);
        // What the command line named is where the studio starts, not what
        // it must keep saying: once a choice has been made here it owns the
        // answer, or an input let go would still read as chosen - and there
        // would still be no way to turn `--input` off.
        self.options.input = None;
        if self.prefs.audio_input != remembered {
            self.prefs.audio_input = remembered;
            self.save_prefs_soon();
            // A different source, so its own level, if this set kept one.
            self.restore_input_level();
        }
    }

    pub(super) fn click_panel(&mut self, x: u16, y: u16) {
        let Some(mut panel) = self.panel else {
            return;
        };
        let entries = self.panel_row_count(panel.kind).max(1);
        let Some(geometry) = DevicePanelView::geometry(self.frame, panel, entries) else {
            self.panel = None;
            self.dirty_frame = true;
            return;
        };
        // The picker now sits over the chip that opened it, so the chip is
        // underneath it and the dismiss-on-click-outside below can no
        // longer reach it. A toggle whose off-switch is buried under itself
        // is worse than one that opened in the wrong corner, so the chip is
        // checked first and closes what it opened.
        if self
            .footer_chip_at(x, y)
            .is_some_and(|(chip, _)| chip == panel.kind)
        {
            self.panel = None;
            self.settle_focus();
            self.dirty_frame = true;
            return;
        }
        if !within(geometry.area, x, y) {
            // A click anywhere else dismisses the picker, as a popover should.
            self.panel = None;
            self.dirty_frame = true;
            return;
        }
        if let Some(kind) = geometry.tab_at(x, y) {
            panel.kind = kind;
            panel.selected = 0;
            self.panel = Some(panel);
        } else if panel.kind == DeviceKind::Midi {
            self.click_midi_row(&mut panel, geometry, x, y);
        } else if panel.kind == DeviceKind::Link {
            if let Some(index) = geometry.entry_at(x, y) {
                panel.selected = index;
                panel.first = geometry.first;
                panel.hold_scroll = true;
                self.panel = Some(panel);
                self.set_link(!self.link.is_joined());
            }
        } else if let Some(index) = geometry.entry_at(x, y)
            && index < self.devices.inventory().entries(panel.kind).len()
        {
            panel.selected = index;
            panel.first = geometry.first;
            panel.hold_scroll = true;
            self.panel = Some(panel);
            // A click on a row does not close the list: a MIDI port is
            // copied, not opened, and the next one is one click away.
            self.activate_device(panel.kind, index, false);
        }
        self.dirty_frame = true;
    }

    /// A click on the MIDI tab: on a box it ticks that box, on a name it
    /// copies the name, on a clock row it steps the port.
    ///
    /// The box a click lands on also becomes the column the keys are on, so
    /// a click followed by Down and Space carries on down the same column
    /// instead of jumping to the other one.
    fn click_midi_row(
        &mut self,
        panel: &mut DevicePanel,
        geometry: super::super::devices::PanelGeometry,
        x: u16,
        y: u16,
    ) {
        let rows = self.midi_rows();
        let Some(index) = geometry.entry_at(x, y) else {
            return;
        };
        let Some(row) = MidiPanelRow::at(index, rows.len()) else {
            return;
        };
        panel.selected = index;
        panel.first = geometry.first;
        panel.hold_scroll = true;
        match row {
            MidiPanelRow::Port(port) => {
                let Some(device) = rows.get(port) else {
                    return;
                };
                match geometry.midi_box_at(x, y) {
                    Some((_, direction)) if device.has(direction) => {
                        panel.midi_column = direction;
                        self.panel = Some(*panel);
                        self.toggle_midi_port(&device.name, direction);
                    }
                    // A dash: there is no port that way to tick.
                    Some(_) => self.panel = Some(*panel),
                    None => {
                        self.panel = Some(*panel);
                        if let Some((_, delta)) = geometry.midi_offset_at(x, y) {
                            self.edit_port_midi_offset(device, Some(delta), false);
                        } else {
                            self.copy_midi_port_name(&device.name);
                        }
                    }
                }
            }
            MidiPanelRow::ClockIn | MidiPanelRow::ClockOut => {
                self.panel = Some(*panel);
                self.step_clock_port(row, true);
            }
            MidiPanelRow::Offset => {
                self.panel = Some(*panel);
                self.set_global_midi_offset(
                    self.ui_settings
                        .midi_offsets
                        .global_ms
                        .saturating_add(geometry.midi_global_offset_step_at(x)),
                );
            }
        }
    }

    /// The orbit chip under the pointer, with the pair it is on.
    pub(super) fn orbit_chip_at(&self, x: u16, y: u16) -> Option<(u8, u8)> {
        let hits = self.footer_hits();
        let (orbit, _) = hits
            .orbits
            .iter()
            .take(hits.orbit_count)
            .find(|(_, rect)| within(*rect, x, y))?;
        let pair = self
            .snapshot
            .as_ref()?
            .orbits
            .iter()
            .find(|level| level.orbit == *orbit)?
            .pair;
        Some((*orbit, pair))
    }

    /// A click on an orbit chip sends the orbit to the next output pair,
    /// round the pairs the device has.
    pub(super) fn route_orbit_next(&mut self, orbit: u8, pair: u8) {
        let pairs = self
            .snapshot
            .as_ref()
            .map(|snapshot| snapshot.output_pairs)
            .unwrap_or(1);
        if pairs <= 1 {
            self.status =
                "this output has one stereo pair - pick a multichannel device to route orbits"
                    .into();
            self.dirty_frame = true;
            return;
        }
        let next = ((u16::from(pair) + 1) % pairs) as u8;
        if self.worker.try_route_orbit(orbit, next) {
            let (left, right) = (u16::from(next) * 2 + 1, u16::from(next) * 2 + 2);
            self.status = format!("orbit {orbit} → outputs {left}/{right}");
            self.log.push(
                LogLevel::Info,
                "route",
                format!("orbit {orbit} → {left}/{right}"),
            );
        }
        self.dirty_frame = true;
    }

    /// The chip a point is over, and the column it starts at - the picker
    /// opens over the chip that named it, not in the far corner.
    pub(super) fn footer_chip_at(&self, x: u16, y: u16) -> Option<(DeviceKind, u16)> {
        let hits = self.footer_hits();
        if within(hits.device_chip, x, y) {
            Some((DeviceKind::AudioOutput, hits.device_chip.x))
        } else if within(hits.midi_chip, x, y) {
            Some((DeviceKind::Midi, hits.midi_chip.x))
        } else {
            None
        }
    }

    pub(super) fn open_device_panel_on(&mut self, kind: DeviceKind, anchor_x: Option<u16>) {
        self.devices.refresh_now(Instant::now());
        self.panel = Some(DevicePanel {
            kind,
            anchor_x,
            ..DevicePanel::default()
        });
        // Opened from a chip, the popover takes the keyboard exactly as the
        // chord-opened one does - Enter must pick a device, not edit the
        // score underneath.
        self.focus_panel(PanelKind::Devices);
        self.status = "devices - Enter picks, Tab switches list, Esc closes".into();
        self.dirty_frame = true;
    }

    /// The level a pointer at this position is asking for, if it is over the
    /// master dock's bar.
    pub(super) fn volume_at(&self, x: u16, y: u16) -> Option<f32> {
        let hits = self.footer_hits();
        let bar = hits.meter;
        // The fader rides on the first row, but both dock rows are its hit
        // target. Legacy conhost only reports whole cells and a one-row rail
        // is unnecessarily hard to keep hold of while dragging.
        let target = Rect::new(bar.x, hits.dock.y, bar.width, hits.dock.height);
        within(target, x, y).then(|| MasterDock::decibels_within(bar, x, self.pointer_subcell))
    }

    pub(super) fn drag_volume(&mut self, x: u16, _y: u16) {
        // A drag that slides outside the bar keeps controlling it, clamped
        // to its ends, which is what every mixer does.
        let bar = self.footer_hits().meter;
        let db = if bar.is_empty() {
            self.master.gain_db()
        } else {
            MasterDock::decibels_within(bar, x, self.pointer_subcell)
        };
        self.set_master_gain_db(db);
    }

    pub(super) fn toggle_device_panel(&mut self) {
        if self.panel.is_some() && self.focus != Focus::Panel(PanelKind::Devices) {
            self.focus_panel(PanelKind::Devices);
            return;
        }
        if self.panel.is_none() {
            self.dismiss_dialogs(Some(PanelKind::Devices));
        }
        self.panel = match self.panel {
            Some(_) => None,
            None => {
                self.devices.refresh_now(Instant::now());
                self.status = "devices - Enter picks, Tab switches list, Esc closes".into();
                Some(DevicePanel::default())
            }
        };
        if self.panel.is_some() {
            self.focus_panel(PanelKind::Devices);
        } else {
            self.focus = Focus::Editor;
        }
        #[cfg(feature = "hydra")]
        self.sync_settings_webcam_preview();
        self.dirty_frame = true;
    }

    /// Returns true when the picker consumed the key.
    #[cfg(test)]
    pub(super) fn handle_panel_key(
        &mut self,
        code: KeyCode,
        primary: bool,
    ) -> Result<bool, RuntimeError> {
        self.handle_panel_key_with_modifiers(code, primary, false)
    }

    pub(super) fn handle_panel_key_with_modifiers(
        &mut self,
        code: KeyCode,
        primary: bool,
        shift: bool,
    ) -> Result<bool, RuntimeError> {
        let Some(mut panel) = self.panel else {
            return Ok(false);
        };
        self.devices.refresh_gamepads();
        let len = self.panel_row_count(panel.kind);
        if panel.kind == DeviceKind::Midi
            && let Some(keep_open) = self.handle_midi_tab_key(&mut panel, code, primary, shift)
        {
            self.panel = keep_open.then_some(panel);
            if !keep_open {
                self.settle_focus();
            }
            self.dirty_frame = true;
            return Ok(true);
        }
        // The Link tab is one checkbox: Space or Enter joins the session
        // or leaves it, and the list stays up to watch the others arrive.
        if panel.kind == DeviceKind::Link
            && (code == KeyCode::Char(' ') || (code == KeyCode::Enter && !primary))
        {
            self.set_link(!self.link.is_joined());
            self.panel = Some(panel);
            self.dirty_frame = true;
            return Ok(true);
        }
        match code {
            KeyCode::Esc => {
                self.panel = None;
                self.status = "devices closed".into();
                // The keys go back to the score, not to a panel that is
                // gone.
                self.settle_focus();
            }
            KeyCode::Char('p') if primary => {
                self.panel = None;
                self.settle_focus();
            }
            KeyCode::Up => {
                panel.move_selection(-1, len);
                panel.settle_scroll(self.frame, len);
                self.panel = Some(panel);
            }
            KeyCode::Down => {
                panel.move_selection(1, len);
                panel.settle_scroll(self.frame, len);
                self.panel = Some(panel);
            }
            KeyCode::PageUp | KeyCode::PageDown => {
                let rows = DevicePanelView::geometry(self.frame, panel, len)
                    .map_or(1, |geometry| geometry.list.height.max(1))
                    as isize;
                panel.move_selection(if code == KeyCode::PageUp { -rows } else { rows }, len);
                panel.settle_scroll(self.frame, len);
                self.panel = Some(panel);
            }
            // Tab and Shift+Tab, and only those. The arrows do not switch
            // tabs here: the reference column gives them to its rows, the
            // settings sheet to its values, and the MIDI tab to its two
            // boxes.
            KeyCode::Tab => {
                panel.next_tab();
                self.panel = Some(panel);
            }
            KeyCode::BackTab => {
                panel.previous_tab();
                self.panel = Some(panel);
            }
            // Plain Enter picks; Ctrl+Enter still belongs to the transport,
            // so a score can be re-evaluated without closing the picker.
            KeyCode::Enter if !primary => self.activate_device(panel.kind, panel.selected, true),
            _ => return Ok(false),
        }
        self.dirty_frame = true;
        Ok(true)
    }

    fn handle_midi_tab_key(
        &mut self,
        panel: &mut DevicePanel,
        code: KeyCode,
        primary: bool,
        shift: bool,
    ) -> Option<bool> {
        let rows = self.midi_rows();
        let row = MidiPanelRow::at(panel.selected, rows.len())?;
        let arrow = if shift { 5 } else { 1 };
        match (code, row) {
            (KeyCode::Left, MidiPanelRow::Port(_)) => panel.midi_column = MidiDirection::In,
            (KeyCode::Right, MidiPanelRow::Port(_)) => panel.midi_column = MidiDirection::Out,
            (KeyCode::Char(' '), MidiPanelRow::Port(index)) => {
                let device = rows.get(index)?;
                self.toggle_midi_port(&device.name, panel.midi_column);
            }
            (KeyCode::Enter, MidiPanelRow::Port(index)) if !primary => {
                let name = rows.get(index)?.name.clone();
                self.copy_midi_port_name(&name);
                return Some(false);
            }
            (_, MidiPanelRow::Port(index)) if !primary => {
                let device = rows.get(index)?;
                if let Some(delta) = midi_offset_step_key(code) {
                    self.edit_port_midi_offset(device, Some(delta), false);
                } else if matches!(code, KeyCode::Char('0')) {
                    self.edit_port_midi_offset(device, None, true);
                } else if matches!(code, KeyCode::Backspace | KeyCode::Delete) {
                    self.edit_port_midi_offset(device, None, false);
                } else {
                    return None;
                }
            }
            (KeyCode::Left, MidiPanelRow::ClockIn | MidiPanelRow::ClockOut) => {
                self.step_clock_port(row, false);
            }
            (
                KeyCode::Right | KeyCode::Char(' ') | KeyCode::Enter,
                MidiPanelRow::ClockIn | MidiPanelRow::ClockOut,
            ) if !primary => self.step_clock_port(row, true),
            (KeyCode::Left, MidiPanelRow::Offset) if !primary => {
                self.set_global_midi_offset(
                    self.ui_settings
                        .midi_offsets
                        .global_ms
                        .saturating_sub(arrow),
                );
            }
            (KeyCode::Right, MidiPanelRow::Offset) if !primary => {
                self.set_global_midi_offset(
                    self.ui_settings
                        .midi_offsets
                        .global_ms
                        .saturating_add(arrow),
                );
            }
            (KeyCode::Char('0') | KeyCode::Backspace | KeyCode::Delete, MidiPanelRow::Offset)
                if !primary =>
            {
                self.set_global_midi_offset(0);
            }
            (_, MidiPanelRow::Offset) if !primary => {
                let delta = midi_offset_step_key(code)?;
                self.set_global_midi_offset(
                    self.ui_settings
                        .midi_offsets
                        .global_ms
                        .saturating_add(delta),
                );
            }
            _ => return None,
        }
        Some(true)
    }

    pub(super) fn midi_rows(&self) -> Vec<super::super::devices::MidiRow> {
        if self.pinned_frame_inputs() {
            return Vec::new();
        }
        let empty = super::super::devices::MidiEnablement::default();
        let enabled = self.midi_enabled.as_ref().unwrap_or(&empty);
        self.devices
            .inventory()
            .midi_rows(enabled, &self.ui_settings.midi_offsets)
    }

    /// Tick or untick one direction of one device, and keep it.
    ///
    /// Unticking the port a clock is running through releases the clock as
    /// well. A clock opens a sender of its own rather than going through the
    /// gate, and a box that said "off" while clock kept pouring into the port
    /// would be the one control on the tab that did not mean what it showed.
    fn toggle_midi_port(&mut self, name: &str, direction: MidiDirection) {
        let Some(enabled) = self.midi_enabled.as_mut() else {
            self.status = "still scanning for MIDI ports - try again in a moment".into();
            return;
        };
        let on = enabled.toggle(direction, name);
        self.keep_midi_enablement();
        let clock = match direction {
            MidiDirection::Out => &mut self.ui_settings.clock_out,
            MidiDirection::In => &mut self.ui_settings.clock_in,
        };
        let released = !on && clock.as_deref() == Some(name);
        if released {
            *clock = None;
            self.prefs.set_ui_settings(&self.ui_settings);
            self.apply_ui_settings();
        }
        self.save_prefs_soon();
        let way = direction.label();
        self.status = match (on, released) {
            (true, _) => format!("{name} - MIDI {way} on"),
            (false, false) => format!("{name} - MIDI {way} off; a score naming it is refused"),
            (false, true) => format!("{name} - MIDI {way} off, and clock {way} with it"),
        };
    }

    /// Step clock in or out to the next ENABLED port that way, or to none.
    ///
    /// Only enabled ports, because a clock sends through a sender of its own
    /// and would otherwise be the one way round the gate.
    fn step_clock_port(&mut self, row: MidiPanelRow, forwards: bool) {
        let direction = if row == MidiPanelRow::ClockIn {
            MidiDirection::In
        } else {
            MidiDirection::Out
        };
        let ports: Vec<String> = self
            .midi_rows()
            .into_iter()
            .filter(|device| device.enabled(direction))
            .map(|device| device.name)
            .collect();
        let clock = match direction {
            MidiDirection::Out => &mut self.ui_settings.clock_out,
            MidiDirection::In => &mut self.ui_settings.clock_in,
        };
        *clock = super::super::settings::step_port(clock, &ports, forwards);
        let now = clock.clone();
        let in_link = self.link.is_joined();
        self.prefs.set_ui_settings(&self.ui_settings);
        self.save_prefs_soon();
        self.apply_ui_settings();
        let way = direction.label();
        self.status = match (now, ports.is_empty()) {
            (Some(port), _) if in_link && !self.link.is_joined() => {
                format!("clock {way} → {port}, and the link session left")
            }
            (Some(port), _) => format!("clock {way} → {port}"),
            (None, true) => format!("clock {way} - tick a port's {way} box to offer it here"),
            (None, false) => format!("clock {way} off"),
        };
    }

    fn set_global_midi_offset(&mut self, ms: i32) {
        let ms = rustel_runtime::midi_bridge::clamp_midi_offset_ms(ms);
        self.ui_settings.midi_offsets.global_ms = ms;
        self.persist_midi_offsets();
        let label = super::super::devices::format_midi_offset_ms(ms);
        self.status = format!(
            "MIDI offset → {label} ({}; - sends earlier, + delays)",
            midi_offset_word(ms)
        );
    }

    fn edit_port_midi_offset(
        &mut self,
        device: &super::super::devices::MidiRow,
        delta: Option<i32>,
        zero: bool,
    ) {
        if !device.has_out {
            self.status = format!("{} has no MIDI output port to offset", device.name);
            return;
        }
        let global = self.ui_settings.midi_offsets.global_ms;
        let global_label = super::super::devices::format_midi_offset_ms(global);
        if let Some(delta) = delta {
            let base = self
                .ui_settings
                .midi_offsets
                .per_port_ms
                .get(&device.name)
                .copied()
                .unwrap_or(global);
            let next =
                rustel_runtime::midi_bridge::clamp_midi_offset_ms(base.saturating_add(delta));
            self.ui_settings
                .midi_offsets
                .per_port_ms
                .insert(device.name.clone(), next);
            let label = super::super::devices::format_midi_offset_ms(next);
            self.status = format!(
                "{} - MIDI offset → {label} ({}; overrides global {global_label}; Del resets)",
                device.name,
                midi_offset_word(next)
            );
        } else if zero && global != 0 {
            self.ui_settings
                .midi_offsets
                .per_port_ms
                .insert(device.name.clone(), 0);
            self.status = format!(
                "{} - MIDI offset → 0 ms (aligned; overrides global {global_label}; Del resets)",
                device.name
            );
        } else {
            self.ui_settings
                .midi_offsets
                .per_port_ms
                .remove(&device.name);
            self.status = format!("{} - MIDI offset → global ({global_label})", device.name);
        }
        self.persist_midi_offsets();
    }

    fn persist_midi_offsets(&mut self) {
        self.prefs.set_ui_settings(&self.ui_settings);
        self.save_prefs_soon();
        self.push_midi_offsets();
    }

    /// Put a MIDI port name on the clipboard, for a score to use.
    fn copy_midi_port_name(&mut self, name: &str) {
        match self.clipboard.set_text(name.to_owned()) {
            Ok(()) => {
                self.status = format!("copied \"{name}\" - paste it into .midi() or midin()");
            }
            Err(error) => self.set_error(
                ErrorOwner::Editor,
                format!("could not copy {name}: {error}"),
            ),
        }
    }

    /// Act on a chosen device: audio outputs move playback, MIDI ports go to
    /// the clipboard by name.
    ///
    /// `dismiss` says whether the picker should close afterwards. A MIDI
    /// port and a pad are not *activated* by choosing them - nothing is
    /// opened, the name is copied - so a click leaves the list up to be
    /// read and clicked again, and Enter is the one that says "that one,
    /// I'm done". Audio in and out really do commit a device, and close
    /// either way.
    pub(super) fn activate_device(&mut self, kind: DeviceKind, index: usize, dismiss: bool) {
        let Some(entry) = self.devices.inventory().entries(kind).get(index).cloned() else {
            return;
        };
        match kind {
            DeviceKind::AudioOutput => {
                if self.worker.try_set_output(&entry.name) {
                    // Stopped, the engine only records the choice; the
                    // footer names it from now, not from the next play.
                    self.resting_output = Some(entry.name.clone());
                    self.status = format!("switching output to {}…", entry.name);
                    self.log
                        .push(LogLevel::Info, "device", format!("output → {}", entry.name));
                } else {
                    self.set_error(
                        ErrorOwner::Engine,
                        format!("the engine is busy; {} was not selected", entry.name),
                    );
                }
            }
            // The `none` row, and Enter on the input already chosen, which
            // says the same thing: no input is open, `s("in")` is silence,
            // and the mixer's `in` strip goes.
            DeviceKind::AudioInput
                if entry.name == NO_INPUT_NAME
                    || self.chosen_input() == Some(entry.name.as_str()) =>
            {
                if self.worker.try_set_input(None) {
                    self.remember_audio_input(None);
                    self.status =
                        "audio in off - s(\"in\") is silence until an input is chosen".into();
                    self.log
                        .push(LogLevel::Info, "device", "input → off".to_owned());
                    self.panel = None;
                } else {
                    self.set_error(
                        ErrorOwner::Engine,
                        "the engine is busy; the input was not let go".into(),
                    );
                }
            }
            DeviceKind::AudioInput => {
                if self.worker.try_set_input(Some(entry.name.clone())) {
                    self.remember_audio_input(Some(&entry.name));
                    self.status = format!(
                        "audio in → {} - s(\"in\") plays it; in:1, in:2… its other channels; none turns it off",
                        entry.name
                    );
                    self.log
                        .push(LogLevel::Info, "device", format!("input → {}", entry.name));
                    self.panel = None;
                } else {
                    self.set_error(
                        ErrorOwner::Engine,
                        format!("the engine is busy; {} was not selected", entry.name),
                    );
                }
            }
            // A MIDI row is acted on by `handle_midi_tab_key`, which knows
            // whether it is a port or a clock row; there is no plain entry to
            // copy here. The Link row is acted on the same way, by its own
            // key and click paths.
            DeviceKind::Midi | DeviceKind::Link => {}
            DeviceKind::Gamepad => {
                let snippet = kind.snippet(&entry.name);
                match self.clipboard.set_text(snippet.clone()) {
                    Ok(()) => {
                        self.status =
                            format!("copied \"{snippet}\" - paste it into .midi() or midin()");
                        if dismiss {
                            self.panel = None;
                        }
                    }
                    Err(error) => self.set_error(
                        ErrorOwner::Editor,
                        format!("could not copy {snippet}: {error}"),
                    ),
                }
            }
        }
        self.dirty_frame = true;
    }
}

#[cfg(test)]
mod tests {
    mod device_picker {
        //! Tests for `app/device_picker.rs`.

        use crate::app::tests::support::*;
        use crate::app::*;

        /// A device picker opened from the footer's audio chip, at the bottom
        /// left, sits over that chip. A second click on the chip closes it,
        /// because the click-outside dismissal cannot reach a chip under the
        /// popover.
        #[test]
        fn the_device_picker_opens_over_the_chip_that_asked_for_it() {
            use crate::devices::DevicePanelView;

            let directory = tempfile::tempdir().expect("temp dir");
            let (mut app, _scene) = plain_app(directory.path(), "$: s(\"bd*4\")\n");
            app.frame = Rect::new(0, 0, 160, 40);
            app.regions = view::regions(app.frame, false, 1, false, false, None, None);
            let chip = app.footer_hits().device_chip;
            assert!(!chip.is_empty(), "the footer draws an output chip");

            mouse(
                &mut app,
                MouseEventKind::Down(MouseButton::Left),
                chip.x,
                chip.y,
            );
            let panel = app.panel.expect("the picker opened");
            let entries = app.devices.inventory().entries(panel.kind).len().max(1);
            let geometry =
                DevicePanelView::geometry(app.frame, panel, entries).expect("it is drawn");
            assert!(
                geometry.area.x <= chip.x && chip.x < geometry.area.right(),
                "the picker at {:?} does not cover the chip at {}",
                geometry.area,
                chip.x
            );
            assert!(
                geometry.area.x + 8 < app.frame.right(),
                "and it is not in the far corner: {:?}",
                geometry.area
            );

            // The chip still closes what it opened.
            mouse(
                &mut app,
                MouseEventKind::Down(MouseButton::Left),
                chip.x,
                chip.y,
            );
            assert!(app.panel.is_none(), "the chip is still a toggle");

            // Opened by the chord instead, it has no chip to sit under and keeps
            // the corner it always had.
            app.toggle_device_panel();
            let panel = app.panel.expect("opened by the chord");
            assert_eq!(panel.anchor_x, None);
            let corner = DevicePanelView::geometry(app.frame, panel, entries).expect("drawn");
            assert_eq!(corner.area.right(), app.frame.right() - 1);
        }

        /// Choosing a MIDI port copies its name and opens nothing, so the list
        /// stays open; Enter chooses and closes. Audio in and out commit a device
        /// and close either way. Space ticks the port under the cursor and the
        /// preferences keep the tick. The clock rows offer only ticked ports, and
        /// unticking the port a clock runs through releases that clock.
        #[test]
        fn ticking_a_midi_port_is_kept_and_the_clock_only_offers_ticked_ports() {
            use crate::devices::{DeviceEntry, DeviceInventory, MidiEnablement};

            let directory = tempfile::tempdir().expect("temp dir");
            let (mut app, _scene) = plain_app(directory.path(), "$: s(\"bd\")\n");
            let port = |name: &str| DeviceEntry {
                name: name.to_owned(),
                id: String::new(),
                detail: String::new(),
                is_default: false,
            };
            let inventory = DeviceInventory {
                midi_outputs: vec![port("Synth")],
                ..DeviceInventory::default()
            };
            app.devices.install_for_tests(inventory.clone());
            // Everything off, as a studio that has turned everything off would be.
            app.midi_enabled = Some(MidiEnablement::from_prefs(Some(&[]), Some(&[]), &inventory));
            app.panel = Some(crate::devices::DevicePanel {
                kind: DeviceKind::Midi,
                ..crate::devices::DevicePanel::default()
            });
            // Rows: 0 = Synth, 1 = clock in, 2 = clock out.
            let press = |app: &mut App, selected: usize, code: KeyCode| {
                let mut panel = app.panel.expect("open");
                panel.selected = selected;
                app.panel = Some(panel);
                app.handle_panel_key(code, false).expect("handled");
            };

            // Nothing ticked: clock out has nothing to offer, and says why.
            press(&mut app, 2, KeyCode::Right);
            assert_eq!(app.ui_settings.clock_out, None);
            assert!(app.status.contains("tick"), "{}", app.status);

            // Tick Synth's out box, and it is kept.
            press(&mut app, 0, KeyCode::Right);
            press(&mut app, 0, KeyCode::Char(' '));
            assert_eq!(app.prefs.midi_out_enabled, Some(vec!["Synth".to_owned()]));
            assert!(app.status.contains("on"), "{}", app.status);

            // Now clock out offers it.
            press(&mut app, 2, KeyCode::Right);
            assert_eq!(app.ui_settings.clock_out.as_deref(), Some("Synth"));

            // Untick it: the port goes, and the clock running through it with it.
            press(&mut app, 0, KeyCode::Char(' '));
            assert_eq!(app.prefs.midi_out_enabled, Some(Vec::new()));
            assert_eq!(app.ui_settings.clock_out, None, "the clock is released");
            assert!(app.status.contains("clock"), "{}", app.status);
        }

        /// A clock port the engine did not take is still owed. The studio
        /// records a port as told only when the send went through, so the
        /// next turn asks again.
        #[test]
        fn a_clock_port_the_engine_did_not_take_is_still_owed() {
            use crate::devices::{DeviceEntry, DeviceInventory, MidiEnablement};

            let directory = tempfile::tempdir().expect("temp dir");
            let (mut app, _scene) = plain_app(directory.path(), "$: s(\"bd\")\n");
            // The engine still runs the clock through Synth, and the settings
            // say none. The turn alone tells it. A clock out of none opens no
            // port.
            app.applied_clock.0 = Some("Synth".into());
            app.ui_settings.clock_out = None;
            for _ in 0..400 {
                app.pump_turn();
                if app.applied_clock.0.is_none() {
                    break;
                }
                std::thread::sleep(Duration::from_millis(5));
            }
            assert_eq!(app.applied_clock.0, None, "no turn told the engine");

            let inventory = DeviceInventory {
                midi_outputs: vec![DeviceEntry {
                    name: "Synth".to_owned(),
                    id: String::new(),
                    detail: String::new(),
                    is_default: false,
                }],
                ..DeviceInventory::default()
            };
            app.devices.install_for_tests(inventory.clone());
            app.midi_enabled = Some(MidiEnablement::from_prefs(
                Some(&["Synth".to_owned()]),
                Some(&[]),
                &inventory,
            ));
            app.panel = Some(crate::devices::DevicePanel {
                kind: DeviceKind::Midi,
                selected: 2,
                ..crate::devices::DevicePanel::default()
            });
            // The engine takes no command from here on.
            app.worker.shutdown();

            app.handle_panel_key(KeyCode::Right, false)
                .expect("handled");
            assert_eq!(app.ui_settings.clock_out.as_deref(), Some("Synth"));
            app.pump_turn();
            assert_eq!(app.applied_clock.0, None, "the engine was never told");
        }

        #[test]
        fn copying_a_midi_port_leaves_the_list_up() {
            use crate::devices::{DeviceEntry, DeviceInventory, DevicePanelView};

            let directory = tempfile::tempdir().expect("temp dir");
            let (mut app, _scene) = plain_app(directory.path(), "$: s(\"bd\")\n");
            app.frame = Rect::new(0, 0, 160, 40);
            let port = |name: &str| DeviceEntry {
                name: name.to_owned(),
                id: String::new(),
                detail: String::new(),
                is_default: false,
            };
            app.devices.install_for_tests(DeviceInventory {
                midi_outputs: vec![port("IAC Driver Bus 1"), port("Scarlett 2i2")],
                ..DeviceInventory::default()
            });
            app.panel = Some(crate::devices::DevicePanel {
                kind: DeviceKind::Midi,
                ..crate::devices::DevicePanel::default()
            });

            // A click on a NAME copies it and leaves the list up for the next one.
            let panel = app.panel.expect("open");
            let rows = app.panel_row_count(panel.kind);
            let geometry = DevicePanelView::geometry(app.frame, panel, rows).expect("drawn");
            app.click_panel(geometry.list.x + 3, geometry.list.y + 1);
            assert!(app.panel.is_some(), "a click leaves the list up");
            assert!(app.status.contains("Scarlett"), "{}", app.status);

            // Enter on a name copies and closes.
            let mut panel = app.panel.expect("still open");
            panel.selected = 0;
            app.panel = Some(panel);
            app.handle_panel_key(KeyCode::Enter, false)
                .expect("handled");
            assert!(app.panel.is_none(), "Enter copies and closes");
            assert!(app.status.contains("IAC Driver Bus 1"), "{}", app.status);
        }

        /// A stopped studio has no stream open, and "no output" said so as if
        /// something were wrong. It names the device the next evaluation opens:
        /// the pick, else the host's default. Playing with nothing open is the
        /// one case that really is no output.
        #[test]
        fn a_stopped_studio_names_the_output_it_will_open() {
            use crate::devices::{DeviceEntry, DeviceInventory};

            let directory = tempfile::tempdir().expect("temp dir");
            let mut app = app_over(directory.path());
            let row = |name: &str, is_default: bool| DeviceEntry {
                name: name.to_owned(),
                id: String::new(),
                detail: String::new(),
                is_default,
            };
            app.devices.install_for_tests(DeviceInventory {
                audio_outputs: vec![row("Speakers (Realtek)", true), row("Scarlett 2i2", false)],
                ..DeviceInventory::default()
            });
            assert_eq!(
                app.resting_output_name(),
                None,
                "the test studio runs on `silent`, which is no output at all"
            );
            app.options.output = None;
            assert_eq!(
                app.resting_output_name().as_deref(),
                Some("Speakers (Realtek)"),
                "nothing chosen: the host's default"
            );

            app.activate_device(DeviceKind::AudioOutput, 1, true);
            assert_eq!(
                app.resting_output_name().as_deref(),
                Some("Scarlett 2i2"),
                "the pick, before anything has played through it"
            );

            app.snapshot = Some(StudioSnapshot {
                playing: true,
                ..StudioSnapshot::default()
            });
            assert_eq!(
                app.resting_output_name(),
                None,
                "playing with no stream open really is no output"
            );
        }

        /// The `none` row clears the input: the remembered choice and the input
        /// named by `--input` on the command line.
        #[test]
        fn the_none_row_lets_the_audio_input_go_for_good() {
            use crate::devices::{DeviceEntry, DeviceInventory};

            let directory = tempfile::tempdir().expect("temp dir");
            let mut app = app_over(directory.path());
            let row = |name: &str| DeviceEntry {
                name: name.to_owned(),
                id: String::new(),
                detail: String::new(),
                is_default: false,
            };
            app.devices.install_for_tests(DeviceInventory {
                audio_inputs: vec![row(NO_INPUT_NAME), row("Scarlett 2i2")],
                ..DeviceInventory::default()
            });

            app.activate_device(DeviceKind::AudioInput, 1, true);
            assert_eq!(app.prefs.audio_input.as_deref(), Some("Scarlett 2i2"));
            assert!(app.input_chosen(), "a chosen input answers for itself");
            assert!(app.panel.is_none(), "choosing closes the picker");

            // What the command line named would otherwise outlive the choice.
            app.options.input = Some("Mic".into());
            app.activate_device(DeviceKind::AudioInput, 0, true);
            assert_eq!(app.prefs.audio_input, None, "forgotten for the next start");
            assert_eq!(app.options.input, None, "and the flag stops answering");
            assert!(!app.input_chosen(), "nothing is chosen now");
            assert!(app.status.contains("audio in off"), "{}", app.status);
            assert!(app.panel.is_none());

            // Pressing it again is not an error: it says the same thing.
            app.activate_device(DeviceKind::AudioInput, 0, true);
            assert!(!app.input_chosen());
            assert!(app.status.contains("audio in off"), "{}", app.status);
        }

        #[test]
        fn a_port_at_a_new_address_keeps_its_tick_clock_and_offset() {
            use crate::devices::{DeviceEntry, DeviceInventory};

            let directory = tempfile::tempdir().expect("temp dir");
            let (mut app, _scene) = plain_app(directory.path(), "$: s(\"bd\")\n");
            let (old, new, equal) = ("Synth:M 20:0", "Synth:M 28:0", "Synth:M 24:0");
            let scan = |app: &mut App, ports: &[&str]| {
                let port = |name: &&str| DeviceEntry {
                    name: (*name).to_owned(),
                    id: String::new(),
                    detail: String::new(),
                    is_default: false,
                };
                app.devices.install_for_tests(DeviceInventory {
                    midi_outputs: ports.iter().map(port).collect(),
                    ..DeviceInventory::default()
                });
                app.sync_midi_enablement();
            };
            app.prefs.midi_out_enabled = Some(vec![old.to_owned()]);
            app.prefs.midi_in_enabled = Some(Vec::new());
            scan(&mut app, &[old, equal]);
            assert_eq!(app.prefs.midi_out_off, Some(vec![equal.to_owned()]));
            app.ui_settings.clock_out = Some(old.to_owned());
            let offsets = &mut app.ui_settings.midi_offsets.per_port_ms;
            offsets.insert(old.to_owned(), -7);

            // Switching the equal device off leaves this one's clock alone.
            app.toggle_midi_port(equal, MidiDirection::Out);
            app.toggle_midi_port(equal, MidiDirection::Out);
            assert_eq!(app.ui_settings.clock_out.as_deref(), Some(old));

            scan(&mut app, &[equal]);
            assert_eq!(app.ui_settings.clock_out.as_deref(), Some(old));
            assert_eq!(app.prefs.midi_out_enabled, Some(vec![old.to_owned()]));

            scan(&mut app, &[equal, new]);
            assert_eq!(app.prefs.midi_out_enabled, Some(vec![new.to_owned()]));
            assert_eq!(app.prefs.clock_out.as_deref(), Some(new));
            assert_eq!(app.ui_settings.midi_offsets.effective_ms(new), -7);
            assert_eq!(app.ui_settings.midi_offsets.effective_ms(equal), 0);
        }

        #[test]
        fn midi_offsets_step_override_reset_and_sync_to_engine() {
            use crate::devices::{DeviceEntry, DeviceInventory, MidiEnablement};

            let directory = tempfile::tempdir().expect("temp dir");
            let (mut app, _scene) = plain_app(directory.path(), "$: s(\"bd\")\n");
            let port = |name: &str| DeviceEntry {
                name: name.to_owned(),
                id: String::new(),
                detail: String::new(),
                is_default: false,
            };
            let inventory = DeviceInventory {
                midi_outputs: vec![port("Synth")],
                midi_inputs: vec![port("Keys")],
                ..DeviceInventory::default()
            };
            app.devices.install_for_tests(inventory.clone());
            app.midi_enabled = Some(MidiEnablement::from_prefs(None, None, &inventory));
            app.panel = Some(crate::devices::DevicePanel {
                kind: DeviceKind::Midi,
                ..crate::devices::DevicePanel::default()
            });
            // Rows: 0 = Synth (out), 1 = Keys (in only), 2 = clock in, 3 = clock out, 4 = offset.
            let press = |app: &mut App, selected: usize, code: KeyCode, shift: bool| {
                let mut panel = app.panel.expect("open");
                panel.selected = selected;
                app.panel = Some(panel);
                app.handle_panel_key_with_modifiers(code, false, shift)
                    .expect("handled");
            };

            press(&mut app, 4, KeyCode::Left, false);
            press(&mut app, 4, KeyCode::Left, true);
            assert_eq!(app.ui_settings.midi_offsets.global_ms, -6);
            assert_eq!(app.prefs.midi_offset_ms, Some(-6));
            assert!(app.status.contains("earlier"), "{}", app.status);

            press(&mut app, 0, KeyCode::Char('-'), false);
            assert_eq!(
                app.ui_settings.midi_offsets.per_port_ms.get("Synth"),
                Some(&-7)
            );
            press(&mut app, 0, KeyCode::Char('0'), false);
            assert_eq!(
                app.ui_settings.midi_offsets.per_port_ms.get("Synth"),
                Some(&0)
            );
            press(&mut app, 0, KeyCode::Delete, false);
            assert_eq!(app.ui_settings.midi_offsets.per_port_ms.get("Synth"), None);

            press(&mut app, 1, KeyCode::Char('-'), false);
            assert_eq!(app.ui_settings.midi_offsets.per_port_ms.get("Keys"), None);

            for _ in 0..400 {
                app.pump_turn();
                if app.applied_midi_offsets == app.ui_settings.midi_offsets {
                    break;
                }
                std::thread::sleep(Duration::from_millis(5));
            }
            assert_eq!(app.applied_midi_offsets, app.ui_settings.midi_offsets);
        }
    }
}
