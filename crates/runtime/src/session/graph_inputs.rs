//! Resolve a port on the producer. Sounding graphs only read its atomic values.

use super::Session;
use rustel_audio::rustel_kabel::{Inputs, Note};
use rustel_core::{host_value::Pointer, midi_in::InputPort};
use std::sync::Arc;

struct GraphInputs {
    pointer: Option<Pointer>,
    port: Option<Arc<InputPort>>,
}

impl Session {
    pub(super) fn graph_inputs(&self) -> Arc<rustel_audio::KabelInputProvider> {
        let pointer = self.config.pointer.clone();
        let bus = self.midi_input_bus();
        Arc::new(move || {
            Arc::new(GraphInputs {
                pointer: pointer.clone(),
                port: bus.find("0"),
            })
        })
    }
}

impl Inputs for GraphInputs {
    fn mouse(&self) -> (f64, f64) {
        self.pointer.as_ref().map_or((0.0, 0.0), |p| {
            (p.x.get() * 2.0 - 1.0, p.y.get() * 2.0 - 1.0)
        })
    }

    fn cc(&self, channel: u8, controller: u8) -> Option<u8> {
        self.port
            .as_ref()?
            .raw_cc(i32::from(controller), i32::from(channel))
    }

    fn note(&self, channel: u8, voice: usize, voices: usize) -> Option<Note> {
        let (note, velocity, sequence) = self.port.as_ref()?.held_note(channel, voice, voices)?;
        Some(Note {
            note,
            velocity,
            sequence,
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::SessionConfig;

    #[test]
    fn a_device_attached_before_the_score_follows_live_controls() {
        let pointer = Pointer::default();
        let session = Session::with_config(SessionConfig::default().with_pointer(pointer.clone()))
            .expect("session");
        let provider = session.graph_inputs();
        let (_, port) = session.midi_input_bus().intern("0").expect("MIDI port");
        port.track_notes();
        let inputs = provider();
        assert_eq!(inputs.cc(0, 74), None);
        port.observe_control_change(1, 74, 0);
        port.observe_note_on(0, 1, 60, 95);
        pointer.x.set(0.25);
        pointer.y.set(0.75);
        assert_eq!(inputs.mouse(), (-0.5, 0.5));
        assert_eq!(inputs.cc(0, 74), Some(0));
        assert_eq!(inputs.note(1, 0, 1).expect("held note").velocity, 95);
        port.observe_note_off(1, 60);
        assert_eq!(inputs.note(0, 0, 1), None);
    }
}
