//! Score parts: texts that evaluate apart and play together as one stack.
//!
//! A part is one score text with a scope of its own. An install of a part
//! changes that part only: the stack of every part installs as one score,
//! so the other parts play on as they were and run no code again. The
//! realm keeps the build of each part: see [`rustel_jsruntime::PartBuild`].
//!
//! ```text
//!  evaluate the text of part a      part b in play
//!               \                       /
//!         stage: stack(a, b) in the active slot
//!                          |
//!            probe, then commit: one generation plays the stack
//!                          |
//!            failed: the last good stack plays on
//! ```
//!
//! A stack has no one text to replay, as a direct pattern has none, so a
//! panic recovery does not bring it back. A rollback gives the part that
//! changed last its text before that change, and the other parts play on. A
//! part that left stays out. An install of a whole score ends the parts.

use std::collections::BTreeMap;

use super::*;
use rustel_jsruntime::PartBuild;

/// The name of one score text among the parts that play together.
#[derive(Clone, Copy, Debug, Eq, Hash, Ord, PartialEq, PartialOrd)]
pub struct PartId(pub u64);

/// What one install does to the parts.
#[derive(Clone, Copy, Debug)]
pub(super) enum PartChange {
    /// The text that evaluates is the new text of the part.
    Set(PartId),
    /// The part leaves the stack.
    Remove(PartId),
}

type Text = (Arc<str>, Language);

/// The texts of the parts in play.
#[derive(Default)]
pub(super) struct PartTexts {
    playing: BTreeMap<PartId, Text>,
    /// The part that changed last and its text, which a display shows. A
    /// part that left has the empty text.
    pub(super) changed: Option<(PartId, Text)>,
    /// What a rollback of the last change plays, until the output plays that
    /// change.
    #[cfg(feature = "device-audio")]
    replaced: Option<Replaced>,
}

#[cfg(feature = "device-audio")]
struct Replaced {
    generation: u64,
    part: PartId,
    /// `None` leaves the part out: it joined the stack, or it left.
    text: Option<Text>,
}

impl PartTexts {
    /// Record `change`, which `generation` put in play.
    pub(super) fn commit(
        &mut self,
        change: PartChange,
        source: &str,
        language: Language,
        generation: u64,
    ) {
        let text = (Arc::from(source), language);
        let (part, before) = match change {
            PartChange::Set(part) => (part, self.playing.insert(part, text.clone())),
            PartChange::Remove(part) => {
                self.playing.remove(&part);
                (part, None)
            }
        };
        self.changed = Some((part, text));
        #[cfg(feature = "device-audio")]
        {
            self.replaced = Some(Replaced {
                generation,
                part,
                text: before,
            });
        }
        #[cfg(not(feature = "device-audio"))]
        let _ = (before, generation);
    }

    /// Keep the change of `generation`, which the output played.
    #[cfg(feature = "device-audio")]
    pub(super) fn settle(&mut self, generation: u64) {
        self.replaced
            .take_if(|replaced| replaced.generation <= generation);
    }
}

impl Session {
    /// The part of the stack in play that changed last, also when it left
    /// the stack. [`Self::active_score`] gives its text.
    pub fn changed_part(&self) -> Option<PartId> {
        self.part_texts.changed.as_ref().map(|(part, _)| *part)
    }

    /// Whether part `part` plays in the stack.
    pub fn plays_part(&self, part: PartId) -> bool {
        self.js.plays_part(part.0)
    }

    /// Put back what the generation in play replaced in the stack, after the
    /// producer refused that generation. The part gets its last text again,
    /// or stays out when it had none. The other parts do not evaluate again.
    /// A stack that came back too late goes back again.
    #[cfg(feature = "device-audio")]
    pub(super) fn rollback_part(
        &mut self,
        clock: impl FnMut() -> f64,
    ) -> Result<RollbackAttempt, RuntimeError> {
        let generation = self.generation();
        let Some(replaced) = self
            .part_texts
            .replaced
            .take_if(|replaced| replaced.generation == generation)
        else {
            return Ok(RollbackAttempt::Unavailable);
        };
        let attempt = match &replaced.text {
            Some((text, language)) => {
                let transport = Arc::clone(&self.transport);
                self.next_origin = self.origins.of(generation);
                self.install_part(PartChange::Set(replaced.part), |session| {
                    session.evaluate_live_score_cancellable_seeded(
                        text,
                        *language,
                        Duration::from_millis(1),
                        transport.stopped_flag(),
                        clock,
                        None,
                    )
                })?
            }
            // This part alone replaced silence, or a score that the producer
            // keeps for its own rollback.
            None if self.part_texts.playing.keys().eq([&replaced.part]) => {
                return Ok(RollbackAttempt::Unavailable);
            }
            None => {
                self.install_live_without(replaced.part, clock)?;
                LiveScoreAttempt::Applied(self.generation())
            }
        };
        let applied = matches!(attempt, LiveScoreAttempt::Applied(_));
        if !applied {
            self.next_origin = ScoreOrigin::Own;
        }
        // The refused text is no target for a later rollback.
        self.part_texts.replaced = Some(Replaced {
            generation: self.generation(),
            ..replaced
        });
        Ok(if applied {
            RollbackAttempt::Applied
        } else {
            RollbackAttempt::Deferred
        })
    }

    /// Evaluate `source` as part `part` of the stack in play, as
    /// [`Self::evaluate_as`] evaluates a score. Only this part changes: the
    /// other parts play on and do not evaluate again. A text that fails, or
    /// a stack that fails its probe, changes nothing, and the stack in play
    /// plays on with the last good text of this part.
    ///
    /// A part that sets its tempo sets the tempo of the stack, and a part
    /// that sets none keeps the tempo in play. The first part of a stack
    /// that sets none plays at the tempo of its origin: see [`ScoreOrigin`].
    /// The parts of one stack have one origin, which
    /// [`Self::set_next_origin`] sets: a part of another origin is refused.
    ///
    /// What a session holds for one text, its orchestra, visuals, theme,
    /// MIDI inputs and plugin lanes, follows the part that installed last.
    /// Shared text reaches none of these.
    pub fn evaluate_part(
        &mut self,
        part: PartId,
        source: &str,
        language: Language,
    ) -> Result<(), RuntimeError> {
        self.install_part(PartChange::Set(part), |session| {
            session.evaluate_as(source, language)
        })
    }

    /// [`Self::evaluate_part`] on the running timeline at `now`, as
    /// [`Self::reload_at_cancellable`] reloads a score. Gives the generation
    /// in play.
    pub fn reload_part_at_cancellable(
        &mut self,
        part: PartId,
        source: &str,
        language: Language,
        now: f64,
        cancellation: &AtomicBool,
    ) -> Result<u64, RuntimeError> {
        self.install_part(PartChange::Set(part), |session| {
            session.reload_at_cancellable(source, language, now, cancellation)
        })
    }

    /// [`Self::evaluate_part`] for a playing device, as
    /// [`Self::reload_with_clock_cancellable`] reloads a score. Gives the
    /// generation in play.
    #[cfg(feature = "device-audio")]
    pub fn reload_part_with_clock_cancellable<F>(
        &mut self,
        part: PartId,
        source: &str,
        language: Language,
        cancellation: &AtomicBool,
        clock: F,
    ) -> Result<u64, RuntimeError>
    where
        F: FnMut() -> f64,
    {
        self.install_part(PartChange::Set(part), |session| {
            session.reload_with_clock_cancellable(source, language, cancellation, clock)
        })
    }

    /// Take part `part` out of the stack in play, on the running timeline at
    /// `now`. False when no such part plays: nothing installs then.
    pub fn remove_part_at(&mut self, part: PartId, now: f64) -> Result<bool, RuntimeError> {
        if !self.js.plays_part(part.0) {
            return Ok(false);
        }
        self.install_without(part, now, |session, nothing| {
            session.install_evaluated_score(nothing, "", now, false)
        })?;
        Ok(true)
    }

    /// [`Self::remove_part_at`] for a playing device, as
    /// [`Self::reload_part_with_clock_cancellable`] changes a part.
    #[cfg(feature = "device-audio")]
    pub fn remove_part_with_clock(
        &mut self,
        part: PartId,
        clock: impl FnMut() -> f64,
    ) -> Result<bool, RuntimeError> {
        if !self.js.plays_part(part.0) {
            return Ok(false);
        }
        self.install_live_without(part, clock)?;
        Ok(true)
    }

    /// [`Self::install_without`] with the time before the takeover that an
    /// edit of a playing score has.
    #[cfg(feature = "device-audio")]
    fn install_live_without(
        &mut self,
        part: PartId,
        mut clock: impl FnMut() -> f64,
    ) -> Result<(), RuntimeError> {
        let now = clock();
        self.install_without(part, now, |session, nothing| {
            session.install_evaluated_score_with_clock(
                nothing,
                "",
                Some(now),
                false,
                #[cfg(feature = "vst")]
                false,
                &mut clock,
            )
        })
    }

    /// Run `install`, an install of the stack in play with no part `part`.
    /// The part can be out already: the same stack then installs again.
    fn install_without(
        &mut self,
        part: PartId,
        now: f64,
        install: impl FnOnce(&mut Self, EvaluatedScore) -> Result<(), RuntimeError>,
    ) -> Result<(), RuntimeError> {
        Self::validate_reload_clock(now)?;
        // A part that leaves runs no text, so the stack keeps its origin.
        self.next_origin = self.origins.of(self.generation());
        self.install_part(PartChange::Remove(part), |session| {
            session.with_panic_recovery(now, |session| {
                install(session, EvaluatedScore::silence(Language::Strudel))
            })
        })
    }

    /// End the parts. The stack in play plays on as one score, and the next
    /// part starts a new stack.
    pub fn clear_parts(&mut self) {
        self.part_texts = PartTexts::default();
        self.js.clear_parts();
        if let Some(own) = &self.parked_own_js {
            own.clear_parts();
        }
    }

    /// The tempo of an install whose text sets none, or `None` to keep the
    /// tempo in play. A part that joins a stack in play keeps its tempo.
    /// Any other install takes the tempo of its origin.
    pub(super) fn unset_cps(&self, part: Option<PartChange>, origin: ScoreOrigin) -> Option<f64> {
        if part.is_some() && self.js.plays_parts() {
            None
        } else {
            origin.unset_cps()
        }
    }

    /// Run `install`, one install of a text, as `change` to the parts.
    fn install_part<T>(
        &mut self,
        change: PartChange,
        install: impl FnOnce(&mut Self) -> Result<T, RuntimeError>,
    ) -> Result<T, RuntimeError> {
        if self.js.plays_parts() && self.next_origin != self.origins.of(self.generation()) {
            self.forget_failed_reload_intent();
            return Err(RuntimeError::Message(
                "own and shared text do not play in one stack of parts".into(),
            ));
        }
        // A part owns the settings of the session, as a script score does,
        // so a mini-notation part parses under them.
        self.claim_core_settings();
        self.next_part = Some(change);
        let installed = install(self);
        // A commit took the change. A failed install leaves no change, no
        // mark and no staged stack, and the last good stack plays on.
        self.next_part = None;
        if installed.is_err()
            && !self.panic_poisoned
            && !matches!(installed, Err(RuntimeError::Panic(_)))
        {
            self.forget_failed_reload_intent();
            self.js.discard_part();
            self.js
                .restore_last_good_active()
                .map_err(|error| RuntimeError::Js(error.to_string()))?;
        }
        installed
    }

    /// Stage the change of a part install in the active slot, and give the
    /// score that installs the stack: the stack, with the effects of the text
    /// of the part. A text with no script, a mini-notation score or a
    /// silence, installs with no effects. Any other install is as it was.
    pub(super) fn stage_part(
        &self,
        evaluated: EvaluatedScore,
    ) -> Result<EvaluatedScore, RuntimeError> {
        let Some(change) = self.next_part else {
            return Ok(evaluated);
        };
        let stage = |session: &Self, build: PartBuild| {
            let (PartChange::Set(PartId(key)) | PartChange::Remove(PartId(key))) = change;
            let build = match change {
                PartChange::Set(_) => build,
                PartChange::Remove(_) => PartBuild::Removed,
            };
            let scripted = session
                .js
                .stage_part(key, build)
                .map_err(RuntimeError::from)?;
            let stack = session.js.active_pattern_for_session().ok_or_else(|| {
                RuntimeError::Js("the stack of parts is not in the active slot".into())
            })?;
            Ok::<_, RuntimeError>((stack, scripted))
        };
        Ok(match evaluated {
            EvaluatedScore::Score {
                pattern,
                effects,
                settings,
                csound,
                language,
                source,
            } => {
                let (stack, scripted) = stage(self, PartBuild::Active(pattern))?;
                EvaluatedScore::Score {
                    pattern: stack,
                    effects,
                    settings,
                    csound,
                    language,
                    source: if scripted {
                        EvaluateSource::JavaScript
                    } else {
                        source
                    },
                }
            }
            EvaluatedScore::Native {
                pattern,
                language,
                settings,
            } => {
                let (stack, scripted) = stage(self, PartBuild::Detached(pattern))?;
                EvaluatedScore::Score {
                    pattern: stack,
                    effects: ScoreEffects::default(),
                    settings: settings
                        .unwrap_or_else(|| self.js.snapshot_published_runtime_settings()),
                    csound: None,
                    language,
                    source: if scripted {
                        EvaluateSource::JavaScript
                    } else {
                        EvaluateSource::MiniRust
                    },
                }
            }
        })
    }
}
