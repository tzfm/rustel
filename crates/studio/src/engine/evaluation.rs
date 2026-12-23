use super::*;
use rustel_transpiler::Language;

impl StudioEngine {
    /// Evaluate the editor buffer. If playback is stopped this also opens a
    /// fresh device and starts at cycle zero; otherwise it stages a continuous
    /// replacement and lets the producer publish the cutover transactionally.
    pub fn evaluate(
        &mut self,
        source: &str,
        language: Language,
    ) -> Result<StudioInstall, RuntimeError> {
        self.evaluate_guarded(source, language, || false)
    }

    /// Evaluate only while `cancelled` remains false. On a stopped engine the
    /// transport is armed before the guard is rechecked and is never cleared
    /// again inside startup, so a newer UI Stop cannot be lost to a restart
    /// race while the device is opening.
    pub fn evaluate_guarded(
        &mut self,
        source: &str,
        language: Language,
        cancelled: impl Fn() -> bool,
    ) -> Result<StudioInstall, RuntimeError> {
        // A rewind sets its flag on the session before this call, and the
        // install consumes it. A refused score, a throw or a cancellation
        // installs nothing. A flag that stays set would rewind the next
        // unrelated save, so a failed evaluation clears it below.
        self.sync_polyphony();
        // The evaluation and the producer turns share this thread, so a slow
        // compile drains the scheduled ring. Time it only while playing: a
        // stopped engine has no ring to drain.
        let was_live = self.live.is_some();
        if was_live {
            self.match_replacement_headroom_to_producer();
        }
        let started = std::time::Instant::now();
        let tempo_sets = self.session.score_tempo_sets();
        let result = self.evaluate_guarded_inner(source, language, cancelled);
        // Only an evaluation that installed prices the next one. A start
        // times its own evaluation, without the open of its output: see
        // [`Self::start_on`].
        if was_live && result.is_ok() {
            self.last_live_evaluation = started.elapsed();
            self.follow_horizon_to_evaluation(self.last_live_evaluation);
        }
        self.sync_recovered_session();
        self.sync_polyphony();
        if result.is_ok() {
            // A fresh evaluation may have settled a tempo of its own;
            // the session hears it once, and only if it moved.
            self.publish_link_tempo(tempo_sets);
        }
        if result.is_err() {
            self.session.clear_next_from_zero();
            self.session.clear_next_origin();
        }
        // Taken by the install; one that never ran leaves it for nobody.
        // The document stays for the next install.
        self.next_install.preview = false;
        self.next_install.origin = rustel_runtime::ScoreOrigin::Own;
        self.next_install.part = None;
        result
    }

    /// Take one part out of a live multi-part stack and schedule the cutover.
    /// Returns `false` when no such part is playing.
    pub fn remove_part(&mut self, part: rustel_runtime::PartId) -> Result<bool, RuntimeError> {
        if self.live.is_none() {
            return self.session.remove_part_at(part, 0.0);
        }
        self.match_replacement_headroom_to_producer();
        self.shield_evaluation()?;
        let live = self.live.as_ref().expect("checked live playback");
        let generation_before = self.session.generation();
        let removed = self
            .session
            .remove_part_with_clock(part, || live.device.clock_seconds())?;
        self.sync_recovered_session();
        if !removed {
            return Ok(false);
        }
        let generation_after = self.session.generation();
        if let Some(live) = self.live.as_mut() {
            live.producer
                .arm_replacement(generation_before, generation_after);
        }
        Ok(true)
    }

    /// Raise the session horizon when an evaluation of the playing score ran
    /// close to the audio scheduled ahead of the clock. See
    /// [`horizon_for_evaluation`] for the window it keeps. A faster
    /// evaluation lowers it halfway to what it needs, so one slow edit does
    /// not keep a long horizon for the life of the engine.
    fn follow_horizon_to_evaluation(&mut self, evaluation: std::time::Duration) {
        let needed = horizon_for_evaluation(evaluation);
        let horizon = needed.max((self.live_horizon + needed) / 2.0);
        if horizon != self.live_horizon {
            self.live_horizon = horizon;
            self.session.set_horizon(horizon);
        }
    }

    /// Put the producer's measured turn time under a replacement's takeover
    /// headroom. The default pricing answers an edit in 80 ms, which a
    /// machine whose producer turns take longer cannot meet: the first
    /// window publishes after its takeover and the edit rolls back. One
    /// measured turn plus the default response time keeps the window open as
    /// long as the machine needs, and no longer.
    ///
    /// Until the producer has measured a cutover of its own, the last
    /// evaluation stands in for one: an evaluation and a first window cost
    /// the same machine the same order of work, and the probe that prices
    /// the takeover covers the query but not the conversion of the voices
    /// the window installs. A first save on a slow machine bounced once and
    /// landed on the retry before this; with the evaluation in the floor it
    /// lands the first time.
    fn match_replacement_headroom_to_producer(&mut self) {
        let Some(playback) = self.live.as_ref() else {
            return;
        };
        let floor = playback
            .producer
            .observed_turn_high_water()
            .map(|turn| turn + LIVE_REPLACEMENT_MIN_HEADROOM)
            .unwrap_or(Duration::ZERO)
            .max(self.last_live_evaluation + LIVE_REPLACEMENT_MIN_HEADROOM)
            .min(Duration::from_secs_f64(MAX_LIVE_HORIZON));
        self.session.set_replacement_headroom_floor(floor);
    }

    /// Whether the next score starts the transport from cycle zero: nothing
    /// plays, the last score rings out, or a preview plays alone.
    pub(super) fn next_score_starts(&self) -> bool {
        self.live.is_none()
            || self.is_stopping()
            || (self.awaiting_score && !self.next_install.preview)
    }

    fn evaluate_guarded_inner(
        &mut self,
        source: &str,
        language: Language,
        cancelled: impl Fn() -> bool,
    ) -> Result<StudioInstall, RuntimeError> {
        if self.next_score_starts() {
            // Evaluating while a tail is still ringing out, or over a preview
            // alone, means "play this now": finish the stop at once and start
            // fresh from cycle zero.
            if self.live.is_some() {
                let _ = self.stop(self.config.stop_timeout);
            }
            self.session.transport().start();
            if cancelled() {
                self.session.transport().stop();
                return Err(RuntimeError::Cancelled);
            }
            return self.evaluate_and_start_armed(source, language);
        }

        if cancelled() {
            return Err(RuntimeError::Cancelled);
        }
        // The edit comes before the copies a close sent home: the start goes
        // on, and the edit plays as in the async mode.
        #[cfg(feature = "vst")]
        self.end_start_returning();
        if self.start_is_held() {
            return self.replace_held_start(source, language);
        }
        // An edit played now supersedes a launch still waiting, and one
        // fired but not yet heard. A launch of another part waits on.
        if self.another_part_waits(self.next_install.part) {
            self.abandon_landing(false, false);
        } else {
            self.supersede_launch();
        }
        match self.reload_live(source, language)? {
            Some(install) => Ok(install),
            None => Ok(self.hold_for_plugins(source, language)),
        }
    }

    /// Run one setup file on the session heap.
    ///
    /// Setup is not a score and this is not [`Self::evaluate_guarded`]: no
    /// transport is started, no device opened, no graph replaced, no
    /// generation cut, no launch cancelled. What it leaves behind is what
    /// the next score can call.
    ///
    /// `shutdown` cancels it, not the transport's stopped flag. The stopped
    /// flag is set from the moment a stop is requested until the next
    /// evaluate starts the transport again. If the evaluator read it, every
    /// setup applied from a stopped studio would be cancelled, and most
    /// setups are written there. The interface thread sets it as soon as
    /// the key is pressed, so it could also abort a setup mid-turn and
    /// leave the heap partly changed. A Stop concerns the transport, and a
    /// setup does not touch the transport. Shutdown still interrupts a
    /// runaway setup through QuickJS's interrupt handler, and the
    /// evaluation budget bounds it in both cases.
    pub fn evaluate_prebake_guarded(
        &mut self,
        source: &str,
        shutdown: &std::sync::atomic::AtomicBool,
    ) -> Result<(), RuntimeError> {
        self.session.consume_audio_confirmations();
        let now = self
            .live
            .as_ref()
            .map_or(0.0, |live| live.device.clock_seconds());
        let result = self
            .session
            .evaluate_prebake_cancellable_at(source, now, shutdown);
        self.sync_recovered_session();
        result?;
        // A setup is where `samples(...)` and `preload(...)` belong, so
        // start to load what it names now and do not wait for the first
        // score to ask. The setup is not the score: it does not take the
        // score's place here, so the sweep keeps the playing score's
        // sounds. The setup is already applied, so a failed warm-up is
        // reported and does not fail the setup.
        if let Err(error) = self.warm_names(source, SETUP_SAMPLE_WARM_BUDGET) {
            self.sync_recovered_session();
            queue_diagnostic(
                &mut self.pending_diagnostics,
                StudioDiagnostic::runtime(&error, true),
            );
        }
        Ok(())
    }

    /// Surface property names added or updated by the most recent successful
    /// prebake evaluation.
    pub fn defined_setup_names(&self) -> Vec<String> {
        self.session.defined_setup_names().to_vec()
    }

    /// Replace the sounding score continuously: the reload is staged, the
    /// producer publishes the cutover transactionally. `None` when the
    /// session holds the edit for its plugin copies: see
    /// [`rustel_runtime::Session::reload_live`]. Nothing installs then, and
    /// the install mark stays for the next install.
    pub(super) fn reload_live(
        &mut self,
        source: &str,
        language: Language,
    ) -> Result<Option<StudioInstall>, RuntimeError> {
        let mark = self.next_install.take();
        let tempo_sets = self.session.score_tempo_sets();
        self.ensure_input();
        // A reload evaluates the score's own tempo; when an outside clock is
        // followed the next tick puts it straight back, not a fifth of a
        // second later.
        if self.clock_in.is_some() {
            self.follower.hurry();
        }
        self.shield_evaluation()?;
        #[cfg(feature = "vst")]
        let waits = self.waits_for_sounds();
        self.apply_install_mark(&mark);
        let (generation_before, generation_after) = {
            let live = self.live.as_ref().expect("checked live playback");
            self.session
                .set_schedule_lead(live.device.schedule_lead_seconds());
            self.session
                .set_continuity_margin(live.device.continuity_margin_seconds());
            let generation_before = self.session.generation();
            let transport = self.session.transport();
            let clock = || live.device.clock_seconds();
            // A part of a stack plays at once: a stack has no plugin lanes.
            // In the async mode an edit plays at once, and a note plays
            // with no plugin until its copy is ready.
            let generation_after = if let Some(part) = mark.part {
                self.session.reload_part_with_clock_cancellable(
                    part,
                    source,
                    language,
                    transport.stopped_flag(),
                    clock,
                )?
            } else {
                #[cfg(feature = "vst")]
                let generation_after = {
                    self.session.set_plugin_wait(waits);
                    let reloaded = self.session.reload_live(
                        source,
                        language,
                        transport.stopped_flag(),
                        clock,
                    )?;
                    match reloaded {
                        rustel_runtime::LiveReload::Installed(generation) => generation,
                        rustel_runtime::LiveReload::Waiting => {
                            self.next_install = mark;
                            return Ok(None);
                        }
                    }
                };
                #[cfg(not(feature = "vst"))]
                let generation_after = self.session.reload_with_clock_cancellable(
                    source,
                    language,
                    transport.stopped_flag(),
                    clock,
                )?;
                generation_after
            };
            (generation_before, generation_after)
        };
        let live = self
            .live
            .as_mut()
            .expect("live playback survived evaluation");
        live.producer
            .arm_replacement(generation_before, generation_after);
        // A real score now owns this transport. It may have reused the
        // silent device an audition opened, but the score's cycle must keep
        // running after the audition finishes.
        live.audition_owned = false;
        self.warm_source(source, language, LIVE_RELOAD_SAMPLE_WARM_BUDGET)?;
        self.note_install_for_played(generation_after, mark.preview, source);
        self.follow_edit(source, language);
        // The room has been replaced by `source`, whatever the launch or edit
        // that asked for it: a fired rewind remembered for the grace no
        // longer speaks for what sounds.
        self.recent_rewind = None;
        // A launch and a held edit install here too, not only an edit
        // played now: the Link session hears each one's tempo.
        self.publish_link_tempo(tempo_sets);
        Ok(Some(StudioInstall {
            generation: generation_after,
            source_revision: source_revision(source),
            pending_cutover: true,
            answered_repeat: false,
            held: false,
        }))
    }

    /// Prepares the plugin copies of a text that plays later: see
    /// [`rustel_runtime::Session::prepare_reload`]. The text plays from
    /// `from_cycle`, and is of `document`: see
    /// [`Self::mark_next_install_document`]. In the wait mode the session
    /// holds the text while a copy is not ready. In the async mode the
    /// builds start, and nothing waits. The shield keeps the score in play
    /// sounding through the evaluation. A text that fails here fails again
    /// when it plays, and says so then.
    ///
    /// The call prepares nothing for a session with no plugins on its
    /// output, or for a text with no `vst` in a session where no evaluation
    /// ran a plugin call: a set with no plugin costs no second evaluation.
    /// Such a session builds the copies of a chain from a setup helper when
    /// the text plays. `Some(true)` when the prepare ran. `None` when a new
    /// score waits for its first window: the call prepares nothing then. A
    /// launch asks again at a later turn of its countdown. A held edit
    /// builds its copies at its landing.
    #[cfg(feature = "vst")]
    pub(super) fn prepare_live(
        &mut self,
        source: &str,
        language: Language,
        from_cycle: f64,
        mark: InstallMark,
    ) -> Option<bool> {
        // Text from a shared session or a stack part plays no plugin, so it has
        // nothing to prepare, and it runs nowhere before its own install.
        if mark.origin != rustel_runtime::ScoreOrigin::Own
            || mark.part.is_some()
            || !self.plays_plugins(source, language)
        {
            return Some(false);
        }
        // A new score that waits for its first window publishes it before
        // its takeover. An evaluation here holds this thread past it, and
        // the producer rolls that score back.
        let live = self.live.as_ref().expect("checked live playback");
        if live.device.generation() != self.session.generation() {
            return None;
        }
        if self.shield_evaluation().is_err() {
            return Some(false);
        }
        self.session.set_plugin_wait(self.waits_for_sounds());
        self.session.set_plugin_document(mark.document);
        let live = self.live.as_ref().expect("checked live playback");
        let transport = self.session.transport();
        let _ = self.session.prepare_reload(
            source,
            language,
            from_cycle,
            transport.stopped_flag(),
            || live.device.clock_seconds(),
        );
        Some(true)
    }

    /// True for a text that asks the plugin host: a text that is not `mini`,
    /// on an output with plugins, with `vst` in the text or in a session
    /// where an evaluation ran a plugin call. A set with no plugin asks the
    /// plugin host nothing for its texts.
    #[cfg(feature = "vst")]
    pub(super) fn plays_plugins(&self, source: &str, language: Language) -> bool {
        language != Language::Mini
            && self.session.plugins_live()
            && (source.contains("vst") || self.session.ran_plugin_calls())
    }

    /// Prepares the plugin copies of the armed launch, in each mode: see
    /// [`Self::prepare_live`]. The arm calls it, and each turn of the
    /// countdown before the fire time, a head-room before the line: a launch
    /// armed while a new score waits for its first window prepares at a
    /// later turn. Past the fire time the launch does not prepare: the fire
    /// evaluates the text. A prepare that ends past the fire time lets the
    /// line pass, as a launch that waits for its sounds does, and the launch
    /// takes the next line. A launch with nothing to prepare keeps its line.
    #[cfg(feature = "vst")]
    pub(super) fn prepare_launch(&mut self) {
        let Some(pending) = self.pending_launch.as_ref() else {
            return;
        };
        if pending.prepared {
            return;
        }
        let (source, language) = (pending.source.clone(), pending.language);
        let from_cycle = if pending.rewind {
            0.0
        } else {
            pending.boundary_cycle
        };
        let mark = pending.mark;
        let Some(ran) = self.prepare_live(&source, language, from_cycle, mark) else {
            return;
        };
        if let Some(pending) = self.pending_launch.as_mut() {
            pending.prepared = true;
        }
        if !ran {
            return;
        }
        let now = self.device_time();
        let Some(pending) = self.pending_launch.as_ref() else {
            return;
        };
        if now >= self.pending_line_time(pending, now) - self.launch_headroom() {
            self.launch_takes_next_line(
                now,
                "plugin prepare ran past the head-room - the launch takes the next line",
            );
        }
    }

    /// Keeps the score in play sounding through an evaluation on this
    /// thread: the producer queues more audio ahead, and the staged messages
    /// of the score in play go out now.
    fn shield_evaluation(&mut self) -> Result<(), RuntimeError> {
        self.session.consume_audio_confirmations();
        self.sync_played_score();
        let mut shield_audio = Vec::new();
        {
            let live = self.live.as_mut().expect("checked live playback");
            let device = &live.device;
            live.producer
                .reap_completed_output(device.completed_intake_frames(), device.sample_rate());
            let mut played = PlayedSink {
                by_score: &mut self.played_by_score,
                by_text: &mut self.played_by_text,
                samples: &self.retained_samples,
                library: self.session.sample_library().cloned(),
                use_until: &mut self.sample_use_until,
                sample_rate: device.sample_rate(),
                from: self.played_from_generation,
                text_from: self.text_from_generation,
            };
            let mut reverbs = LiveReverbBatch::default();
            let shield = live.producer.shield_reload_with_clock_and_preparation(
                &mut self.session,
                || device.clock_seconds(),
                device.sample_rate(),
                |events| {
                    device
                        .prepare_kabel_events(events)
                        .map_err(RuntimeError::ResourceLimit)
                },
                |events| LiveReverbBatch::install_inserts(device, events),
                |event| {
                    reverbs.observe_prepared(device, &event);
                    let pushed = device.push(event.clone());
                    if pushed {
                        let frontier = device.render_frontier_frames();
                        played.note(&event, frontier, device.restart_lead());
                        shield_audio.push(UiAcceptedOnset::scalar(&event));
                    }
                    pushed
                },
            );
            let preparation_started = Instant::now();
            reverbs.flush(device);
            self.session
                .record_live_asset_preparation(preparation_started.elapsed());
            shield?;
        }
        self.pending_accepted_audio.extend(shield_audio);
        self.session.consume_audio_confirmations();
        // The replacement's collect would replace what the shield's pass
        // staged before the tick drains: the [`ShieldHold`] takes what must
        // wait, and MIDI short of an armed line goes to the bridge now.
        #[cfg(any(feature = "osc", feature = "mqtt", feature = "serial"))]
        self.shield_hold.take_staged(&mut self.session);
        {
            let (device_now, armed_line, sample_rate) = {
                let device = &self.live.as_ref().expect("checked live playback").device;
                (
                    device.clock_seconds(),
                    device.armed_line_frame(),
                    device.sample_rate(),
                )
            };
            let mut midi = self.session.take_pending_midi();
            self.shield_hold
                .hold_midi_past(&mut midi, armed_line, sample_rate);
            self.dispatch_midi(midi, device_now);
        }
        Ok(())
    }

    /// Open a fresh device and evaluate once. The first producer turn finishes
    /// anchoring cycle zero after input and sample preparation.
    pub fn evaluate_and_start(
        &mut self,
        source: &str,
        language: Language,
    ) -> Result<StudioInstall, RuntimeError> {
        if self.live.is_some() {
            return self.evaluate(source, language);
        }

        self.session.transport().start();
        self.evaluate_and_start_armed(source, language)
    }

    fn evaluate_and_start_armed(
        &mut self,
        source: &str,
        language: Language,
    ) -> Result<StudioInstall, RuntimeError> {
        debug_assert!(self.live.is_none());
        self.sync_polyphony();
        #[cfg(target_os = "linux")]
        self.refresh_idle_default_output();
        // The live device carries the input from here: the monitor's stream
        // goes before the output opens, so the two never hold one microphone.
        self.input_monitor = None;
        if self
            .piano_output
            .as_ref()
            .is_none_or(|device| device.input_name().is_none())
        {
            self.input_opened_for = None;
        }
        self.sync_input_channels();

        let was_piano_output = self.piano_output.is_some();
        // A parked output stayed open through the last stop, so this set
        // adopts its stream instead of opening one.
        let parked = self.piano_output.take();
        let mut device = match parked.map_or_else(|| self.open_output(), Ok) {
            Ok(device) => device,
            Err(error) => {
                self.session.transport().stop();
                return Err(runtime_device_error(error));
            }
        };
        if let Err(error) = self
            .session
            .bind_audio_confirmations(device.confirmations())
        {
            self.session.transport().stop();
            self.restore_failed_start_device(device, was_piano_output);
            return Err(error);
        }
        if let Err(error) = device.arm_callback_tripwire_checked() {
            self.session.transport().stop();
            // A piano output may already carry a real callback violation.
            // Retire it so the next launch opens a fresh reporting window.
            device.stop();
            drop(device);
            return Err(RuntimeError::Audio(error.to_string()));
        }

        let lead_deadline = Instant::now() + DEVICE_LEAD_WAIT;
        while device.report().playback_latency_nanos == 0 && Instant::now() < lead_deadline {
            std::thread::sleep(Duration::from_millis(5));
        }
        self.start_on(device, source, language, was_piano_output)
    }

    /// Evaluate `source` onto a freshly opened `device` and make it the
    /// live playback. Cycle zero is anchored by the first producer turn,
    /// once the start's first window has loaded in wait mode.
    pub(super) fn start_on(
        &mut self,
        device: LiveScalarDevice,
        source: &str,
        language: Language,
        was_piano_output: bool,
    ) -> Result<StudioInstall, RuntimeError> {
        let started = Instant::now();
        let mark = self.next_install.take();
        // Log what opened, once: the host, the device and the buffer
        // size. It is a log note, so it does not take the status line
        // from the install that follows ("playing from the top").
        queue_diagnostic(
            &mut self.pending_diagnostics,
            StudioDiagnostic::note("audio", device.audio_facts().output().describe_one_line()),
        );
        self.session
            .set_schedule_lead(device.schedule_lead_seconds());
        self.session
            .set_continuity_margin(device.continuity_margin_seconds());

        let transport = self.session.transport();
        // Starting from a stopped transport begins a fresh score or stack.
        self.session.clear_parts();
        self.apply_install_mark(&mark);
        let evaluation = match mark.part {
            Some(part) => self.session.reload_part_at_cancellable(
                part,
                source,
                language,
                device.clock_seconds(),
                transport.stopped_flag(),
            ),
            None => self.session.reload_at_cancellable(
                source,
                language,
                device.clock_seconds(),
                transport.stopped_flag(),
            ),
        };
        let generation = match evaluation {
            Ok(generation) => generation,
            Err(error) => {
                transport.stop();
                self.restore_failed_start_device(device, was_piano_output);
                return Err(error);
            }
        };
        if transport.is_stopped() {
            self.restore_failed_start_device(device, was_piano_output);
            return Err(RuntimeError::Cancelled);
        }

        if let Err(error) = self
            .warm_source(source, language, STARTUP_SAMPLE_WARM_BUDGET)
            .and_then(|_| self.follow_start(source, language))
        {
            transport.stop();
            self.restore_failed_start_device(device, was_piano_output);
            return Err(error);
        }
        let producer = match LiveFileProducer::unwatched(self.config.poll_interval) {
            Ok(mut producer) => {
                producer.adopt_recovery_epoch(&self.session);
                producer
            }
            Err(error) => {
                transport.stop();
                self.restore_failed_start_device(device, was_piano_output);
                return Err(error);
            }
        };
        // Provisional UI mapping. Input opening, sample transfer and the
        // worker's first Hydra turn still happen before audio can be queued;
        // the first producer turn refreshes this anchor after that work.
        let anchor = device.clock_seconds()
            + device.schedule_lead_seconds()
            + self.config.start_preroll.as_secs_f64();
        self.session.restart_transport_at(anchor);
        // A restart has no outgoing audible generation. Discard any continuity
        // cursor created while replacing the retained stopped graph.
        let _ = self.session.take_requery_takeover();
        device.set_generation(generation, 0, TakeoverCut::None);
        device.set_analysis_enabled(false);
        device.set_visual_analysis_mask(0);
        self.sync_polyphony();
        device.set_max_polyphony(self.session.max_polyphony());
        device.set_master_gain(self.master.gain());
        // Set the limiter here as well as on every turn: a set or a setting
        // can ask for a limiter before the first tick reaches the device.
        device.set_limiter(self.master.limiter());
        device.set_limiter_makeup(self.master.limiter_makeup());

        // A failed install leaves a parked output silent. Resume only once
        // its new generation and producer are ready.
        device.resume();
        self.ui.reset();
        // Each set gets its MIDI troubles told afresh.
        {
            self.midi_trouble_reported = [false; 4];
        }
        // And its serial ones. A port that was not there when the studio
        // opened is remembered as absent for good otherwise, so an adapter
        // plugged in later never gets its frames and never gets a word
        // about why. The outputs themselves stay: an open still in flight
        // from the last set cannot be called back, so this set adopts it
        // rather than asking the driver for the same port a second time.
        #[cfg(feature = "serial")]
        {
            self.serial_outputs.begin_set();
            self.serial_reported = std::collections::BTreeSet::new();
        }
        self.piano_has_score_tail = false;
        self.piano_tail_silent_since = None;
        self.stopped_device_time = None;
        // The output plays now, and gives back each copy its chains do not
        // name.
        #[cfg(feature = "vst")]
        {
            self.closed_plugin_copies = false;
        }
        // The install below starts the performer's score, unless it is a
        // preview's.
        self.awaiting_score = true;
        self.live = Some(StudioPlayback {
            registry: Arc::new(rustel_runtime::capability_registry_for_dispatch(
                device.dispatch(),
            )),
            device,
            producer,
            initial_start_generation: Some(generation),
            pressure_monitor: EnginePressureMonitor::default(),
            started_at: Instant::now(),
            progress_at: Duration::ZERO,
            progress_clock: 0,
            last_recycle_at: None,
            last_step_error: None,
            last_fx_reverb_refusals: 0,
            draining: None,
            audition: None,
            run: None,
            audition_owned: false,
        });

        self.note_install_for_played(generation, mark.preview, source);
        // The first save of the set prices its takeover from this start.
        self.last_live_evaluation = started.elapsed();

        Ok(StudioInstall {
            generation,
            source_revision: source_revision(source),
            pending_cutover: false,
            answered_repeat: false,
            held: false,
        })
    }

    /// What an install means for what the score has sounded. A snippet
    /// previewed under the set counts from the sets as they stood, and the
    /// score put back - any install that is not a preview - returns to
    /// them: see [`Self::played_before_preview`]. A different text starts
    /// [`Self::played_by_text`] afresh, and a transport starts on it.
    pub(super) fn note_install_for_played(&mut self, generation: u64, preview: bool, source: &str) {
        if preview {
            if self.played_before_preview.is_none() {
                self.played_before_preview =
                    Some((self.played_by_score.clone(), self.played_by_text.clone()));
            }
            return;
        }
        if let Some((by_score, by_text)) = self.played_before_preview.take() {
            self.played_by_score = by_score;
            self.played_by_text = by_text;
            self.played_from_generation = generation;
            self.protection_generation = self.protection_generation.wrapping_add(1);
            self.idle_swept = false;
        }
        if self.played_text.as_deref() != Some(source) {
            self.played_by_text.clear();
            self.text_from_generation = generation;
            self.played_text = Some(source.to_owned());
            self.played_reset_pending = true;
        }
        if std::mem::take(&mut self.awaiting_score) {
            self.played_by_score.clone_from(&self.played_by_text);
        }
    }

    /// A published cutover can still be awaiting callback confirmation.
    /// Keep its rollback material until that confirmation, and restore the
    /// conservative union if the producer has put the previous text back.
    pub(super) fn sync_played_score(&mut self) {
        if !self.played_reset_pending || self.played_before_preview.is_some() {
            return;
        }
        let Some(source) = self.session.active_source() else {
            return;
        };
        let generation = self.session.generation();
        if self.current_score != source {
            let source = source.to_owned();
            let language = self.active_language();
            self.restore_played_score(&source);
            if let Err(error) = self.warm_source(&source, language, LIVE_RELOAD_SAMPLE_WARM_BUDGET)
            {
                self.sync_recovered_session();
                queue_diagnostic(
                    &mut self.pending_diagnostics,
                    StudioDiagnostic::runtime(&error, true),
                );
                return;
            }
        }
        if self.session.confirmed_audio_generation() == Some(generation) {
            self.played_by_score.clone_from(&self.played_by_text);
            self.played_from_generation =
                self.played_from_generation.max(self.text_from_generation);
            self.played_reset_pending = false;
            self.protection_generation = self.protection_generation.wrapping_add(1);
            self.idle_swept = false;
        }
    }

    /// The language of [`Session::active_source`].
    pub(super) fn active_language(&self) -> Language {
        let score = self.session.active_score();
        score.map(|(_, language)| language).unwrap_or_default()
    }

    pub(super) fn restore_played_score(&mut self, source: &str) {
        self.played_by_text.clone_from(&self.played_by_score);
        if self.played_text.is_some() {
            self.played_text = Some(source.to_owned());
        }
        self.text_from_generation = self.session.generation();
    }

    /// The transport has ended: what its last text sounded stays while a
    /// tab holds that text, and the rest goes, a snippet previewed under
    /// it included.
    pub(super) fn end_played(&mut self) {
        if let Some((by_score, by_text)) = self.played_before_preview.take() {
            self.played_by_score = by_score;
            self.played_by_text = by_text;
        }
        self.played_from_generation = 0;
        self.text_from_generation = 0;
        self.played_reset_pending = false;
        if self.played_text.is_none() {
            self.played_by_text.clear();
        }
        self.played_by_score.clone_from(&self.played_by_text);
    }

    /// Open the output on silence, for a preview while nothing plays.
    /// Silence is no score of the performer's, so what the last one
    /// sounded stays kept for it. It is of no scene either: it installs in
    /// [`rustel_runtime::PREVIEW_DOCUMENT`], and the document mark stays.
    pub(super) fn start_silence(&mut self) -> Result<(), RuntimeError> {
        let document = self.next_install.document;
        self.next_install = InstallMark {
            preview: true,
            document: rustel_runtime::PREVIEW_DOCUMENT,
            origin: rustel_runtime::ScoreOrigin::Own,
            part: None,
        };
        let started = self
            .evaluate_and_start("silence", Language::Strudel)
            .map(drop);
        self.next_install.document = document;
        started
    }

    /// Apply one install's document and origin marks to the session.
    pub(super) fn apply_install_mark(&mut self, mark: &InstallMark) {
        #[cfg(feature = "vst")]
        self.session.set_plugin_document(mark.document);
        self.session.set_next_origin(mark.origin);
    }

    /// Say whose text the next install runs: see
    /// [`rustel_runtime::ScoreOrigin`].
    pub fn mark_next_install_origin(&mut self, origin: rustel_runtime::ScoreOrigin) {
        self.next_install.origin = origin;
    }

    /// Say which part of a stack the score handed over next replaces, or
    /// `None` for a whole score: see [`rustel_runtime::PartId`].
    pub fn mark_next_install_part(&mut self, part: Option<rustel_runtime::PartId>) {
        self.next_install.part = part;
    }

    /// Say whether the score handed over next is a snippet previewed under
    /// the set rather than the performer's own: see
    /// [`Self::played_before_preview`]. The worker says it with every
    /// evaluation, the way it plants a rewind.
    pub fn mark_next_install_preview(&mut self, preview: bool) {
        self.next_install.preview = preview;
    }

    /// Say the document of the score handed over next: the scene id of its
    /// tab, or [`rustel_runtime::PREVIEW_DOCUMENT`] for a snippet heard
    /// alone. The session keeps the plugin copies of each open scene that
    /// does not play: see [`rustel_runtime::Session::set_plugin_document`].
    /// The worker says it with every evaluation. The mark stays until the
    /// next mark, so an install with no mark of its own is of the document
    /// before.
    pub fn mark_next_install_document(&mut self, document: u64) {
        self.next_install.document = document;
    }

    pub(super) fn restore_failed_start_device(
        &mut self,
        device: LiveScalarDevice,
        was_piano_output: bool,
    ) {
        if was_piano_output && device.check_health().is_ok() {
            self.piano_output = Some(device);
        } else {
            device.stop();
        }
    }

    pub(super) fn open_output(
        &self,
    ) -> Result<LiveScalarDevice, rustel_audio::DevicePlaybackError> {
        let mut options = rustel_audio::LiveOutputOptions::default()
            .with_dispatch(self.session.config().dsp_dispatch);
        if let Some(frames) = self.config.output_buffer_frames {
            options =
                options.with_buffer_preference(rustel_audio::AudioBufferPreference::Frames(frames));
        }
        let device = LiveScalarDevice::start_output_with_options(
            self.preferred_output.as_deref(),
            self.session.generation(),
            options,
        )?;
        if let Some(library) = self.session.sample_library() {
            library.set_render_rate(device.sample_rate());
        }
        self.session.attach_instruments(&device);
        Ok(device)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::engine::tests::*;
    mod panic_recovery {
        use super::*;
        use rustel_runtime::SessionPanicPoint;

        #[test]
        fn a_slow_evaluation_widens_the_horizon_it_drew_down() {
            assert_eq!(
                horizon_for_evaluation(Duration::from_millis(50)),
                DEFAULT_HORIZON,
                "a fast compile keeps the default horizon"
            );
            assert_eq!(
                horizon_for_evaluation(Duration::from_millis(600)),
                1.3,
                "twice the compile plus a tenth"
            );
            assert_eq!(
                horizon_for_evaluation(Duration::from_secs(30)),
                MAX_LIVE_HORIZON,
                "and never past the cap"
            );
        }

        const GOOD: &str = "note('c3').s('sine').fast(8)";
        const CANDIDATE: &str = "note('g4').s('triangle').fast(8)";

        fn playing_score() -> StudioEngine {
            let mut engine = StudioEngine::new(StudioConfig {
                output: Some(rustel_audio::SILENT_OUTPUT_NAME.to_owned()),
                ..StudioConfig::default()
            })
            .expect("studio");
            engine.session.evaluate(GOOD).expect("good score");
            play_silently(&mut engine);
            wait_for_audio(&mut engine);
            engine
        }

        fn wait_for_audio(engine: &mut StudioEngine) {
            let deadline = Instant::now() + Duration::from_secs(5);
            loop {
                engine.tick(accepted).expect("engine stays open");
                if engine.session.confirmed_audio_generation() == Some(engine.generation()) {
                    return;
                }
                assert!(
                    Instant::now() < deadline,
                    "the restored score did not sound"
                );
                std::thread::sleep(Duration::from_millis(5));
            }
        }

        /// Only a save that installed prices the edits after it. A slow
        /// save that throws leaves the next good save one ordinary response
        /// time ahead of the clock. The long horizon a slow good save asked
        /// for comes back down with the fast saves after it.
        #[test]
        fn a_slow_save_prices_the_next_edits_only_while_it_lasts() {
            const SLOW: &str = "const until = Date.now() + 600\nwhile (Date.now() < until) {}\n";
            let mut engine = playing_score();
            engine
                .evaluate(&format!("{SLOW}throw new Error('no')"), Language::Strudel)
                .expect_err("the save throws");
            engine
                .evaluate(CANDIDATE, Language::Strudel)
                .expect("good score");
            let now = engine
                .live
                .as_ref()
                .expect("playing")
                .device
                .clock_seconds();
            let takeover = engine
                .session
                .take_requery_takeover_time()
                .expect("an edit names its takeover");
            assert!(
                takeover - now < 0.4,
                "the edit waits {:.3} s",
                takeover - now
            );

            wait_for_audio(&mut engine);
            engine
                .evaluate(&format!("{SLOW}{GOOD}"), Language::Strudel)
                .expect("slow good score");
            let slow = engine.session.config().horizon;
            assert!(slow > 1.0, "the slow save widens the horizon: {slow}");
            for source in [CANDIDATE, GOOD, CANDIDATE, GOOD] {
                wait_for_audio(&mut engine);
                engine
                    .evaluate(source, Language::Strudel)
                    .expect("fast save");
            }
            let after = engine.session.config().horizon;
            assert!(after < 0.8, "the horizon came back down to {after}");
        }

        #[test]
        fn panicking_candidate_keeps_the_device_and_last_good_score() {
            for point in [
                SessionPanicPoint::Evaluation,
                SessionPanicPoint::ReplacementProbe,
                SessionPanicPoint::Install,
            ] {
                let mut engine = playing_score();
                let stream = engine.device_report().unwrap().stream_id;
                engine.session.inject_panic_for_test(point);
                let error = engine
                    .evaluate(CANDIDATE, Language::Strudel)
                    .expect_err("refused score");
                assert!(matches!(error, RuntimeError::Panic(_)), "{error}");
                assert!(engine.is_playing(), "panic closed the output");
                assert_eq!(engine.active_source(), Some(GOOD));
                assert_eq!(engine.device_report().unwrap().stream_id, stream);
                wait_for_audio(&mut engine);
                assert_eq!(engine.active_source(), Some(GOOD));
                engine
                    .evaluate(CANDIDATE, Language::Strudel)
                    .expect("next edit works");
                wait_for_audio(&mut engine);
                assert_eq!(engine.active_source(), Some(CANDIDATE));
            }
        }

        #[test]
        fn scheduler_panic_is_reported_and_playback_recovers_on_the_same_device() {
            let mut engine = playing_score();
            let stream = engine.device_report().unwrap().stream_id;
            engine
                .session
                .inject_panic_for_test(SessionPanicPoint::Query);
            let deadline = Instant::now() + Duration::from_secs(5);
            let mut panic = None;
            while panic.is_none() {
                engine
                    .tick(|update| {
                        if let StudioUpdate::Diagnostic(diagnostic) = update
                            && diagnostic.kind == "panic"
                        {
                            panic = Some(diagnostic);
                        }
                        Ok(())
                    })
                    .expect("query panic is contained");
                assert!(Instant::now() < deadline, "panic was not reported");
                std::thread::sleep(Duration::from_millis(5));
            }
            let panic = panic.unwrap();
            assert_eq!(panic.level, StudioDiagnosticLevel::Error);
            assert!(panic.recoverable);
            assert!(panic.message.contains("panic"));
            assert!(engine.is_playing());
            assert_eq!(engine.active_source(), Some(GOOD));
            assert_eq!(engine.device_report().unwrap().stream_id, stream);
            wait_for_audio(&mut engine);
        }

        #[test]
        fn visual_preview_panic_is_reported_and_the_next_producer_turn_recovers() {
            let mut engine = playing_score();
            engine
                .session
                .inject_panic_for_test(SessionPanicPoint::Query);
            let live = engine.live.as_ref().unwrap();
            engine.ui.after_step(
                &mut engine.session,
                &live.device,
                Duration::from_secs(10),
                true,
                false,
                Vec::new(),
                &mut engine.pending_diagnostics,
                &mut accepted,
            );
            assert!(engine.pending_diagnostics.iter().any(|d| d.kind == "panic"));
            assert_eq!(engine.active_source(), Some(GOOD));
            wait_for_audio(&mut engine);
        }

        #[test]
        fn launch_pad_filter_survives_a_rebuilt_session() {
            let mut engine = playing_score();
            engine.set_launch_pads(vec![(60, 1)]);
            engine
                .session
                .inject_panic_for_test(SessionPanicPoint::Evaluation);
            engine
                .evaluate(CANDIDATE, Language::Strudel)
                .expect_err("injected panic");
            let (_, port) = engine.session.midi_input_bus().intern("keyboard").unwrap();
            port.observe_note_on(rustel_core::midi_in::now_nanos(), 1, 60, 100);
            let mut hits = Vec::new();
            port.keys.select(
                0.0,
                4.0,
                rustel_core::midi_in::now_nanos(),
                Some((1, 8)),
                &mut hits,
            );
            assert!(
                hits.is_empty(),
                "scene launch pads must not become notes after recovery"
            );
        }

        #[test]
        fn loading_window_query_panic_is_a_refused_score() {
            let mut engine = playing_score();
            engine
                .session
                .inject_panic_for_test(SessionPanicPoint::Query);
            let error = engine
                .follow_start(GOOD, Language::Strudel)
                .expect_err("loading query panic");
            assert!(matches!(error, RuntimeError::Panic(_)));
            assert_eq!(engine.active_source(), Some(GOOD));
            wait_for_audio(&mut engine);
        }

        #[test]
        fn a_start_whose_first_query_panics_stops_its_transport() {
            let mut engine = StudioEngine::new(StudioConfig {
                output: Some(rustel_audio::SILENT_OUTPUT_NAME.to_owned()),
                ..StudioConfig::default()
            })
            .expect("studio");
            engine.session.transport().start();
            let device =
                LiveScalarDevice::start_silent(48_000, engine.generation()).expect("silent output");
            engine
                .session
                .inject_panic_for_test(SessionPanicPoint::Query);
            let error = engine
                .start_on(device, GOOD, Language::Strudel, false)
                .expect_err("start query panicked");
            assert!(matches!(error, RuntimeError::Panic(_)), "{error}");
            assert!(!engine.is_playing());
            assert!(engine.session.transport().is_stopped());
        }

        #[test]
        fn a_setup_stays_applied_when_the_playing_scores_warm_up_panics() {
            let mut engine = playing_score();
            engine
                .session
                .inject_panic_for_test(SessionPanicPoint::Query);
            engine
                .evaluate_prebake_guarded(
                    "globalThis.setupNote = 48;",
                    &std::sync::atomic::AtomicBool::new(false),
                )
                .expect("the setup applied");
            assert_eq!(engine.session.active_source(), Some(GOOD));
        }
    }

    /// The whole point of a studio prebake: a score calls what the setup
    /// defined, on the same heap, having never been able to before.
    ///
    /// Driven through `StudioEngine` rather than `Session` because the flag
    /// it hands the evaluator is the thing at issue: the transport's
    /// stopped flag is TRUE on an idle studio, and passing that would
    /// cancel every setup a studio ever runs at rest.
    #[test]
    fn a_setup_makes_its_helper_callable_by_the_next_score() {
        let never = std::sync::atomic::AtomicBool::new(false);
        let mut engine = StudioEngine::new(StudioConfig {
            output: Some("silent".to_owned()),
            ..StudioConfig::default()
        })
        .expect("engine");

        // After a stop the transport's stopped flag is true. Passing that
        // flag to the evaluator would cancel every setup that runs on a
        // stopped studio.
        engine.session.transport().stop();
        assert!(engine.session.transport().is_stopped());
        engine
            .evaluate_prebake_guarded("globalThis.riff = () => note(\"c4 e4\")", &never)
            .expect("setup on a stopped studio");
        assert!(
            engine.session.transport().is_stopped(),
            "setup started the transport"
        );

        let generation = engine.session.generation();
        engine.session.transport().start();
        engine.session.evaluate("riff()").expect("score using it");
        assert_ne!(engine.session.generation(), generation);
        let haps = engine
            .session
            .query(
                rustel_fraction::Fraction::ZERO,
                rustel_fraction::Fraction::ONE,
            )
            .expect("query");
        assert!(!haps.is_empty());
        assert!(
            haps.iter()
                .all(|hap| hap.value.show().contains("c4") || hap.value.show().contains("e4")),
            "the score did not get the setup's notes: {haps:?}"
        );

        // A setup that throws leaves the score that is loaded alone.
        let error = engine
            .evaluate_prebake_guarded("throw new Error('bad setup')", &never)
            .expect_err("a throwing setup");
        assert_eq!(error.kind(), "evaluation");
        assert_eq!(engine.session.active_source(), Some("riff()"));

        // And shutdown really does reach a runaway one.
        let closing = std::sync::atomic::AtomicBool::new(true);
        let error = engine
            .evaluate_prebake_guarded("while (true) {}", &closing)
            .expect_err("a setup nobody is waiting for");
        assert_eq!(error.kind(), "cancelled");
    }

    /// `.log()` writes one line for each note that sounds. Each line
    /// arrives at `Info`, the default floor of the log panel, and no
    /// surface paints it as a failure.
    #[test]
    fn log_lines_arrive_as_info_one_per_sounding_note() {
        let mut engine = silent_engine_for_output_selection();
        let mut logs = Vec::new();
        engine
            .evaluate(
                "$: note(\"c\").s(\"sine\").fast(4).log()",
                Language::Strudel,
            )
            .expect("logged score");
        // The notes sound on the device's own clock, so these lines arrive
        // as wall time passes rather than as turns are taken. A fixed
        // number of turns counts whatever happened to have sounded by the
        // last one, which on a busy machine is sometimes nothing at all.
        // Wait for the two lines the assertions below are about instead,
        // and give up only at a deadline no healthy run comes near.
        let deadline = Instant::now() + Duration::from_secs(10);
        let sounded = |logs: &[(String, StudioDiagnosticLevel, String)]| {
            logs.iter().filter(|(kind, _, _)| kind == "log").count()
        };
        while sounded(&logs) < 2 {
            engine
                .tick_at(Duration::from_millis(12), |update| {
                    if let StudioUpdate::Diagnostic(diagnostic) = update {
                        logs.push((
                            diagnostic.kind.clone(),
                            diagnostic.level,
                            diagnostic.message,
                        ));
                    }
                    Ok(())
                })
                .expect("tick");
            assert!(
                Instant::now() < deadline,
                "the notes never sounded: {logs:?}"
            );
            std::thread::sleep(Duration::from_millis(2));
        }
        let hap_lines = logs
            .iter()
            .filter(|(kind, _, _)| kind == "log")
            .collect::<Vec<_>>();
        assert!(hap_lines.len() >= 2, "the notes sounded: {:?}", logs);
        assert!(
            hap_lines
                .iter()
                .all(|(_, level, _)| *level == StudioDiagnosticLevel::Info)
        );
        assert!(
            hap_lines
                .iter()
                .all(|(_, _, message)| message.starts_with("[hap] "))
        );
    }

    #[test]
    fn a_syntax_error_does_not_count_as_engine_pressure_refusal() {
        let mut engine = silent_engine_for_output_selection();
        engine
            .evaluate("note(\"c4\")", Language::Strudel)
            .expect("audible score");
        engine.tick_at(Duration::ZERO, accepted).expect("prefill");
        let _ = engine.snapshot();

        let error = engine
            .evaluate("note(", Language::Strudel)
            .expect_err("invalid syntax");
        assert_eq!(error.kind(), "evaluation");

        engine
            .tick_at(Duration::from_millis(2), accepted)
            .expect("continuation");
        let pressure = engine.snapshot().pressure.expect("still playing");
        assert_eq!(
            pressure.producer_refusals, 0,
            "a typo is not the producer refusing work"
        );
        assert_ne!(pressure.cause, rustel_runtime::EnginePressureCause::Refusal);
    }

    #[test]
    fn replacement_cutover_precedes_the_first_new_generation_push() {
        let mut session = Session::new().expect("session");
        session
            .evaluate("note(\"c4\").fast(4)")
            .expect("initial score");
        session.set_schedule_lead(0.05);
        session.set_continuity_margin(0.05);
        let mut producer =
            LiveFileProducer::unwatched(Duration::from_millis(2)).expect("unwatched producer");
        producer
            .step_unwatched_with_clock_and_cutover(
                &mut session,
                || 0.0,
                48_000,
                |_, _, _| panic!("initial generation must not cut over"),
                |_| true,
            )
            .expect("initial prefill");

        let before = session.generation();
        let transport = session.transport();
        let after = session
            .reload_at_cancellable(
                "note(\"e4\").fast(4)",
                Language::Strudel,
                0.1,
                transport.stopped_flag(),
            )
            .expect("replacement");
        producer.arm_replacement(before, after);

        let actions = std::cell::RefCell::new(Vec::<(&'static str, u64)>::new());
        producer
            .step_unwatched_with_clock_and_cutover(
                &mut session,
                || 0.1,
                48_000,
                |generation, _, _| actions.borrow_mut().push(("cutover", generation)),
                |event| {
                    actions.borrow_mut().push(("push", event.generation));
                    true
                },
            )
            .expect("replacement prefill");
        let actions = actions.into_inner();
        let cutover = actions
            .iter()
            .position(|action| *action == ("cutover", after))
            .expect("device cutover");
        let first_new_push = actions
            .iter()
            .position(|action| *action == ("push", after))
            .expect("new generation push");
        assert!(cutover < first_new_push, "actions: {actions:?}");
    }
}
