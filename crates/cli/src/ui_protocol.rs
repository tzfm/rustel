//! Live-UI control protocol types, layout delivery, and tick intents.

#[cfg(feature = "device-audio")]
use super::*;

/// Per-generation layout delivery. A full/disconnected writer returns the
/// owned record so the 2 ms live loop can retry without reparsing the score or
/// cloning up to 64 visual option payloads.
#[cfg(feature = "device-audio")]
#[derive(Debug, Default)]
pub(crate) struct UiLayoutDelivery {
    pub(crate) observed_generation: Option<u64>,
    pub(crate) delivered_generation: Option<u64>,
    pub(crate) source_revision: Option<String>,
    pub(crate) audio_requested: bool,
    pub(crate) visual_audio_mask: u64,
    pub(crate) sliders: std::collections::BTreeMap<String, rustel_runtime::ui_events::UiSlider>,
    pub(crate) pending: Option<Box<rustel_runtime::ui_events::UiLayoutEnvelope>>,
}

#[cfg(feature = "device-audio")]
impl UiLayoutDelivery {
    #[cfg(test)]
    pub(crate) fn observe(
        &mut self,
        source: &str,
        generation: u64,
    ) -> Result<bool, rustel_runtime::ui_events::UiLayoutValidationError> {
        self.observe_with_lanes(source, Language::Strudel, generation, Vec::new())
    }

    pub(crate) fn observe_with_lanes(
        &mut self,
        source: &str,
        language: Language,
        generation: u64,
        lanes: Vec<rustel_runtime::ui_events::UiLane>,
    ) -> Result<bool, rustel_runtime::ui_events::UiLayoutValidationError> {
        if self.observed_generation == Some(generation) {
            return Ok(false);
        }
        self.observed_generation = Some(generation);
        self.delivered_generation = None;
        self.source_revision = None;
        self.audio_requested = false;
        self.visual_audio_mask = 0;
        self.sliders.clear();
        self.pending = None;
        let layout = rustel_runtime::ui_events::visual_layout_with_lanes(
            source, language, generation, lanes,
        )?;
        self.source_revision = Some(layout.ui_layout.source_revision.clone());
        self.audio_requested = layout.ui_layout.visuals.iter().any(|visual| {
            matches!(
                visual.kind.as_str(),
                "scope" | "tscope" | "fscope" | "spectrum"
            )
        });
        self.visual_audio_mask = layout
            .ui_layout
            .visuals
            .iter()
            .filter(|visual| {
                matches!(
                    visual.kind.as_str(),
                    "scope" | "tscope" | "fscope" | "spectrum"
                )
            })
            .filter_map(|visual| visual.slot)
            .fold(0, |mask, slot| mask | (1_u64 << slot));
        self.sliders.extend(
            layout
                .ui_layout
                .sliders
                .iter()
                .cloned()
                .map(|slider| (slider.id.clone(), slider)),
        );
        self.pending = Some(Box::new(layout));
        Ok(true)
    }

    pub(crate) fn try_deliver(
        &mut self,
        mut send: impl FnMut(
            Box<rustel_runtime::ui_events::UiLayoutEnvelope>,
        ) -> Result<(), Box<rustel_runtime::ui_events::UiLayoutEnvelope>>,
    ) -> bool {
        let Some(layout) = self.pending.take() else {
            return false;
        };
        let generation = layout.ui_layout.generation;
        match send(layout) {
            Ok(()) => {
                self.delivered_generation = Some(generation);
                true
            }
            Err(layout) => {
                self.pending = Some(layout);
                false
            }
        }
    }

    pub(crate) fn ready_for(&self, generation: u64) -> bool {
        self.delivered_generation == Some(generation)
    }

    pub(crate) fn audio_requested(&self) -> bool {
        self.audio_requested
    }

    pub(crate) fn set_slider_value(&mut self, id: &str, value: f64) {
        if let Some(slider) = self.sliders.get_mut(id) {
            slider.value = value;
        }
        if let Some(layout) = self.pending.as_mut()
            && let Some(slider) = layout
                .ui_layout
                .sliders
                .iter_mut()
                .find(|slider| slider.id == id)
        {
            slider.value = value;
        }
    }

    pub(crate) fn sync_slider_values(&mut self, session: &Session) {
        let ids = self.sliders.keys().cloned().collect::<Vec<_>>();
        for id in ids {
            let Some(slider) = self.sliders.get(&id) else {
                continue;
            };
            let Ok(Some(value)) = session.slider_value(&id) else {
                continue;
            };
            if value >= slider.min && value <= slider.max {
                self.set_slider_value(&id, value);
            }
        }
    }
}

#[cfg(feature = "device-audio")]
pub(crate) const UI_CONTROL_PROTOCOL_VERSION: u16 = 1;
#[cfg(feature = "device-audio")]
pub(crate) const MAX_UI_CONTROL_LINE_BYTES: usize = 16 * 1024;
#[cfg(feature = "device-audio")]
pub(crate) const MAX_PENDING_UI_SLIDERS: usize = rustel_runtime::ui_events::MAX_UI_LAYOUT_SLIDERS;
#[cfg(feature = "device-audio")]
pub(crate) const MAX_PENDING_UI_COMMANDS: usize = 64;
#[cfg(feature = "device-audio")]
pub(crate) const MAX_UI_CONTROL_CPS: f64 = 100.0;

#[cfg(feature = "device-audio")]
#[derive(Clone, Debug, serde::Deserialize)]
pub(crate) struct UiControlEnvelope {
    pub(crate) ui_control: UiControlWire,
}

#[cfg(feature = "device-audio")]
#[derive(Clone, Debug, serde::Deserialize)]
pub(crate) struct UiControlWire {
    pub(crate) version: u16,
    #[serde(flatten)]
    pub(crate) body: UiControlBody,
}

#[cfg(feature = "device-audio")]
#[derive(Clone, Copy, Debug, Eq, PartialEq, serde::Deserialize)]
#[serde(rename_all = "snake_case")]
pub(crate) enum UiTransportAction {
    Stop,
    Restart,
}

#[cfg(feature = "device-audio")]
#[derive(Clone, Debug, PartialEq, serde::Deserialize)]
#[serde(untagged)]
pub(crate) enum UiAuditionNote {
    Number(f32),
    Name(String),
}

#[cfg(feature = "device-audio")]
impl UiAuditionNote {
    pub(crate) fn parse_midi(&self) -> Result<f32, String> {
        match self {
            Self::Number(midi) => {
                if midi.is_finite() && (0.0..=127.0).contains(midi) {
                    Ok(*midi)
                } else {
                    Err(format!("MIDI note {midi} must be within 0..=127"))
                }
            }
            Self::Name(name) => rustel_runtime::audition::parse_audition_note(name),
        }
    }
}

#[cfg(feature = "device-audio")]
#[derive(Clone, Debug, PartialEq)]
pub(crate) struct UiAuditionControl {
    pub(crate) sound: String,
    pub(crate) n: Option<f64>,
    pub(crate) note: Option<UiAuditionNote>,
    pub(crate) notes: Option<Vec<UiAuditionNote>>,
    pub(crate) gain: Option<f32>,
    pub(crate) duration: Option<f64>,
    pub(crate) source: Option<String>,
}

#[cfg(feature = "device-audio")]
#[derive(Clone, Debug, serde::Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub(crate) enum UiControlBody {
    Slider {
        generation: u64,
        source_revision: String,
        id: String,
        value: f64,
    },
    LaneSolo {
        lane: Option<u32>,
        #[serde(default)]
        generation: Option<u64>,
        #[serde(default)]
        source_revision: Option<String>,
        #[serde(default)]
        request: Option<String>,
    },
    LaneMute {
        lane: u32,
        muted: bool,
        #[serde(default)]
        generation: Option<u64>,
        #[serde(default)]
        source_revision: Option<String>,
        #[serde(default)]
        request: Option<String>,
    },
    LaneTranspose {
        lane: u32,
        semitones: i16,
        #[serde(default)]
        generation: Option<u64>,
        #[serde(default)]
        source_revision: Option<String>,
        #[serde(default)]
        request: Option<String>,
    },
    Tempo {
        #[serde(default)]
        cps: Option<f64>,
        #[serde(default)]
        bpm: Option<f64>,
        #[serde(default)]
        request: Option<String>,
    },
    Transport {
        action: UiTransportAction,
        #[serde(default)]
        request: Option<String>,
    },
    Audition {
        sound: String,
        #[serde(default)]
        n: Option<f64>,
        #[serde(default)]
        note: Option<UiAuditionNote>,
        #[serde(default)]
        notes: Option<Vec<UiAuditionNote>>,
        #[serde(default)]
        gain: Option<f32>,
        #[serde(default)]
        duration: Option<f64>,
        #[serde(default)]
        source: Option<String>,
        #[serde(default)]
        request: Option<String>,
    },
    AuditionStop {
        #[serde(default)]
        request: Option<String>,
    },
}

#[cfg(feature = "device-audio")]
#[derive(Clone, Debug, PartialEq)]
pub(crate) enum UiDiscreteControlKind {
    LaneSolo { lane: Option<u32> },
    LaneMute { lane: u32, muted: bool },
    LaneTranspose { lane: u32, semitones: i16 },
    Tempo { cps: Option<f64>, bpm: Option<f64> },
    Transport { action: UiTransportAction },
    Audition(UiAuditionControl),
    AuditionStop,
}

#[cfg(feature = "device-audio")]
#[derive(Clone, Debug, PartialEq)]
pub(crate) struct UiDiscreteControl {
    pub(crate) kind: UiDiscreteControlKind,
    pub(crate) generation: Option<u64>,
    pub(crate) source_revision: Option<String>,
    pub(crate) request: Option<String>,
}

#[cfg(feature = "device-audio")]
#[derive(Clone, Debug)]
pub(crate) struct UiSliderControl {
    pub(crate) version: u16,
    pub(crate) kind: String,
    pub(crate) generation: u64,
    pub(crate) source_revision: String,
    pub(crate) id: String,
    pub(crate) value: f64,
}

#[cfg(feature = "device-audio")]
pub(crate) fn valid_source_revision(revision: &str) -> bool {
    revision.len() == 64
        && revision
            .bytes()
            .all(|byte| byte.is_ascii_hexdigit() && !byte.is_ascii_uppercase())
}

#[cfg(feature = "device-audio")]
pub(crate) fn valid_control_request(request: Option<&str>) -> bool {
    request.is_none_or(|id| {
        !id.is_empty() && id.len() <= rustel_runtime::ui_events::MAX_UI_LAYOUT_ID_BYTES
    })
}

#[cfg(feature = "device-audio")]
impl UiSliderControl {
    pub(crate) fn wire_valid(&self) -> bool {
        self.version == UI_CONTROL_PROTOCOL_VERSION
            && self.kind == "slider"
            && valid_source_revision(&self.source_revision)
            && !self.id.is_empty()
            && self.id.len() <= rustel_runtime::ui_events::MAX_UI_LAYOUT_ID_BYTES
            && self
                .id
                .bytes()
                .all(|byte| byte.is_ascii_alphanumeric() || matches!(byte, b'_' | b':' | b'-'))
            && self.value.is_finite()
    }
}

#[cfg(feature = "device-audio")]
impl UiDiscreteControl {
    pub(crate) fn wire_valid(&self) -> bool {
        valid_control_request(self.request.as_deref())
            && self
                .source_revision
                .as_deref()
                .is_none_or(valid_source_revision)
    }
}

#[cfg(feature = "device-audio")]
pub(crate) enum ParsedUiControl {
    Slider(UiSliderControl),
    Discrete(UiDiscreteControl),
}

#[cfg(feature = "device-audio")]
impl UiControlWire {
    pub(crate) fn into_validated(self) -> Option<ParsedUiControl> {
        if self.version != UI_CONTROL_PROTOCOL_VERSION {
            return None;
        }
        match self.body {
            UiControlBody::Slider {
                generation,
                source_revision,
                id,
                value,
            } => {
                let slider = UiSliderControl {
                    version: self.version,
                    kind: "slider".to_owned(),
                    generation,
                    source_revision,
                    id,
                    value,
                };
                slider
                    .wire_valid()
                    .then_some(ParsedUiControl::Slider(slider))
            }
            UiControlBody::LaneSolo {
                lane,
                generation,
                source_revision,
                request,
            } => {
                let command = UiDiscreteControl {
                    kind: UiDiscreteControlKind::LaneSolo { lane },
                    generation,
                    source_revision,
                    request,
                };
                command
                    .wire_valid()
                    .then_some(ParsedUiControl::Discrete(command))
            }
            UiControlBody::LaneMute {
                lane,
                muted,
                generation,
                source_revision,
                request,
            } => {
                let command = UiDiscreteControl {
                    kind: UiDiscreteControlKind::LaneMute { lane, muted },
                    generation,
                    source_revision,
                    request,
                };
                command
                    .wire_valid()
                    .then_some(ParsedUiControl::Discrete(command))
            }
            UiControlBody::LaneTranspose {
                lane,
                semitones,
                generation,
                source_revision,
                request,
            } => {
                let command = UiDiscreteControl {
                    kind: UiDiscreteControlKind::LaneTranspose { lane, semitones },
                    generation,
                    source_revision,
                    request,
                };
                command
                    .wire_valid()
                    .then_some(ParsedUiControl::Discrete(command))
            }
            UiControlBody::Tempo { cps, bpm, request } => {
                let command = UiDiscreteControl {
                    kind: UiDiscreteControlKind::Tempo { cps, bpm },
                    generation: None,
                    source_revision: None,
                    request,
                };
                command
                    .wire_valid()
                    .then_some(ParsedUiControl::Discrete(command))
            }
            UiControlBody::Transport { action, request } => {
                let command = UiDiscreteControl {
                    kind: UiDiscreteControlKind::Transport { action },
                    generation: None,
                    source_revision: None,
                    request,
                };
                command
                    .wire_valid()
                    .then_some(ParsedUiControl::Discrete(command))
            }
            UiControlBody::Audition {
                sound,
                n,
                note,
                notes,
                gain,
                duration,
                source,
                request,
            } => {
                let command = UiDiscreteControl {
                    kind: UiDiscreteControlKind::Audition(UiAuditionControl {
                        sound,
                        n,
                        note,
                        notes,
                        gain,
                        duration,
                        source,
                    }),
                    generation: None,
                    source_revision: None,
                    request,
                };
                command
                    .wire_valid()
                    .then_some(ParsedUiControl::Discrete(command))
            }
            UiControlBody::AuditionStop { request } => {
                let command = UiDiscreteControl {
                    kind: UiDiscreteControlKind::AuditionStop,
                    generation: None,
                    source_revision: None,
                    request,
                };
                command
                    .wire_valid()
                    .then_some(ParsedUiControl::Discrete(command))
            }
        }
    }
}

#[cfg(feature = "device-audio")]
#[derive(Debug)]
pub(crate) struct UiControlInbox {
    // Coalesced latest continuous slider drags, shared only with the stdin reader.
    pub(crate) pending:
        std::sync::Arc<std::sync::Mutex<std::collections::BTreeMap<String, UiSliderControl>>>,
    // Lock-free SPSC receiver for bounded discrete commands from the stdin reader.
    pub(crate) commands: std::sync::mpsc::Receiver<UiDiscreteControl>,
}

#[cfg(feature = "device-audio")]
impl UiControlInbox {
    pub(crate) fn stdin() -> io::Result<Self> {
        let pending = std::sync::Arc::new(std::sync::Mutex::new(std::collections::BTreeMap::new()));
        let (tx, rx) = std::sync::mpsc::sync_channel(MAX_PENDING_UI_COMMANDS);
        let reader_pending = std::sync::Arc::clone(&pending);
        std::thread::Builder::new()
            .name("ui-control-reader".to_owned())
            .spawn(move || {
                read_ui_controls_with_commands(std::io::stdin(), &reader_pending, Some(&tx))
            })?;
        Ok(Self {
            pending,
            commands: rx,
        })
    }

    pub(crate) fn drain(&self) -> Vec<UiSliderControl> {
        // A poisoned mutex must not disable controls for the rest of the set:
        // the map holds only plain data, so recover it like the senders do.
        let mut pending = match self.pending.try_lock() {
            Ok(pending) => pending,
            Err(std::sync::TryLockError::WouldBlock) => return Vec::new(),
            Err(std::sync::TryLockError::Poisoned(poisoned)) => poisoned.into_inner(),
        };
        std::mem::take(&mut *pending).into_values().collect()
    }

    pub(crate) fn drain_commands(&self) -> Vec<UiDiscreteControl> {
        self.commands
            .try_iter()
            .take(MAX_PENDING_UI_COMMANDS)
            .collect()
    }

    pub(crate) fn drain_commands_with_eof(&self) -> (Vec<UiDiscreteControl>, bool) {
        let mut drained = Vec::new();
        let mut eof = false;
        while drained.len() < MAX_PENDING_UI_COMMANDS {
            match self.commands.try_recv() {
                Ok(command) => drained.push(command),
                Err(std::sync::mpsc::TryRecvError::Empty) => break,
                Err(std::sync::mpsc::TryRecvError::Disconnected) => {
                    eof = true;
                    break;
                }
            }
        }
        (drained, eof)
    }
}

#[cfg(feature = "device-audio")]
#[derive(Clone, Debug, Eq, PartialEq)]
pub(crate) enum UiSliderApplyStatus {
    Applied,
    Stale,
    Unknown,
    OutOfRange,
    /// The id is unknown to the runtime (never registered or already gone).
    RuntimeRejected,
    /// The runtime cell exists but the mutation failed inside QuickJS.
    RuntimeFailed(String),
}

/// A query-time control has changed the Session graph, but that generation has
/// not yet proved schedulable and reached the audio consumer.  During this
/// short transactional window the only layout a client may legitimately have
/// is still the audible one.  Retaining both ends lets a corrective value from
/// that exact layout supersede a failed control generation without relaxing
/// source-revision validation for ordinary stale input.
#[cfg(feature = "device-audio")]
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(crate) struct PendingUiControlCutover {
    pub(crate) audible_generation: u64,
    pub(crate) session_generation: u64,
}

#[cfg(feature = "device-audio")]
impl PendingUiControlCutover {
    pub(crate) fn corrective_generation(
        self,
        session_generation: u64,
        audible_generation: u64,
    ) -> Option<u64> {
        (self.session_generation == session_generation
            && self.audible_generation == audible_generation
            && session_generation != audible_generation)
            .then_some(self.audible_generation)
    }
}

/// The external intents one live tick dispatches.
#[cfg(all(
    feature = "device-audio",
    any(
        feature = "midi",
        feature = "osc",
        feature = "mqtt",
        feature = "serial"
    )
))]
pub(crate) struct TickIntents {
    #[cfg(feature = "midi")]
    pub(crate) midi: Vec<rustel_runtime::midi_bridge::MidiOnset>,
    #[cfg(feature = "osc")]
    pub(crate) osc: Vec<(f64, rustel_runtime::osc_bridge::OscOnset)>,
    #[cfg(feature = "mqtt")]
    pub(crate) mqtt: Vec<(f64, rustel_runtime::mqtt_bridge::MqttOnset)>,
    #[cfg(feature = "serial")]
    pub(crate) serial: Vec<(f64, rustel_runtime::serial_bridge::SerialOnset)>,
}
