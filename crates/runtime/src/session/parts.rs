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
//! A stack has no one text to replay, as a direct pattern has none: a
//! rollback or a panic recovery does not bring it back. An install of a
//! whole score ends the parts.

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

impl Session {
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
        Self::validate_reload_clock(now)?;
        // A part that leaves runs no text, so the stack keeps its origin.
        self.next_origin = self.origins.of(self.generation());
        self.install_part(PartChange::Remove(part), |session| {
            session.with_panic_recovery(now, |session| {
                let nothing = EvaluatedScore::silence(Language::Strudel);
                session.install_evaluated_score(nothing, "", now, false)
            })
        })?;
        Ok(true)
    }

    /// End the parts. The stack in play plays on as one score, and the next
    /// part starts a new stack.
    pub fn clear_parts(&mut self) {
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
