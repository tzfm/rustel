//! Live inputs are pulled only by the nodes that use them.
use super::{JsonNode, MAX_CHANNELS, MAX_NAME_BYTES, Node, Op, Program};

/// One held MIDI note. A new press, including a retrigger, changes the sequence.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Note {
    /// MIDI key number, from 0 to 127.
    pub note: u8,
    /// MIDI velocity, from 1 to 127. Zero releases the key.
    pub velocity: u8,
    /// Identifies the press. Changes when the key is struck again.
    pub sequence: u64,
}

/// A host reads these values on the audio thread, without locks or allocation.
/// MIDI channel 0 selects every channel. The other channels run from 1 to 16.
pub trait Inputs: Send + Sync {
    /// Read a zero-based voice among the graph's matching MIDI inputs.
    fn note(&self, _channel: u8, _voice: usize, _voices: usize) -> Option<Note> {
        None
    }

    /// A wire value from 0 to 127, or `None` until the first movement.
    fn cc(&self, _channel: u8, _controller: u8) -> Option<u8> {
        None
    }

    /// Pointer X and Y from -1 to 1. The origin is at the center.
    fn mouse(&self) -> (f64, f64) {
        (0.0, 0.0)
    }

    /// A numeric host control, or `None` for the graph's initial value.
    fn control(&self, _id: f64) -> Option<f64> {
        None
    }

    /// A named host control, or `None` for the graph's initial value.
    fn named_control(&self, _id: &str) -> Option<f64> {
        None
    }
}

impl Inputs for () {}

pub(super) fn midi_channel(value: f64) -> Option<u8> {
    if value == -1.0 {
        Some(0)
    } else {
        (value.fract() == 0.0 && (1.0..=16.0).contains(&value)).then_some(value as u8)
    }
}

impl Program {
    pub(super) fn name(&self, id: &Node) -> &[u8] {
        &self.names[usize::from(id.auxiliary)..id.value as usize]
    }

    /// Whether the graph reads the source with `audioin()`.
    #[must_use]
    pub fn uses_audio_input(&self) -> bool {
        self.nodes[..usize::from(self.graph_count)]
            .iter()
            .any(|node| node.op == Op::Input)
    }

    /// Whether the graph needs a MIDI input port.
    #[must_use]
    pub fn uses_midi(&self) -> bool {
        self.nodes[..usize::from(self.graph_count)]
            .iter()
            .any(|node| {
                matches!(
                    node.op,
                    Op::MidiFreq | Op::MidiGate | Op::MidiVel | Op::MidiCc
                )
            })
    }

    /// Whether the graph reads MIDI, the pointer or a host control.
    #[must_use]
    pub fn uses_controls(&self) -> bool {
        self.uses_midi()
            || self.nodes[..usize::from(self.graph_count)]
                .iter()
                .any(|node| matches!(node.op, Op::Cc | Op::NamedControl | Op::MouseX | Op::MouseY))
    }

    pub(super) fn prepare_inputs(&mut self, graph: &[JsonNode]) -> Result<(), String> {
        let selector = |node: &JsonNode| {
            let Some(&index) = node.inputs.first() else {
                return 0;
            };
            let source = &graph[index];
            if source.kind == "n"
                && let Some(channel) = source.value.as_f64().and_then(midi_channel)
            {
                return usize::from(channel);
            }
            // Dynamic selectors share voices only when fed by the same node.
            17 + index
        };
        let mut names = 0;
        for (index, source) in graph.iter().enumerate() {
            let node = &mut self.nodes[index];
            match node.op {
                Op::MidiFreq | Op::MidiGate | Op::MidiVel => {
                    // A fork creates several nodes. Pair frequency, gate and
                    // velocity by their order within each selector and kind.
                    let channel = selector(source);
                    let mut voices = 0;
                    for (i, other) in graph.iter().enumerate() {
                        if other.kind == source.kind && selector(other) == channel {
                            node.auxiliary += u16::from(i < index);
                            voices += 1;
                        }
                    }
                    if voices > MAX_CHANNELS {
                        return Err(format!(
                            "KabelSalat {} exceeds {MAX_CHANNELS} MIDI voices for one channel selector",
                            source.kind
                        ));
                    }
                    node.value = voices as f64;
                }
                Op::Name => {
                    let name = source.value.as_str().expect("string constant");
                    let end = names + name.len();
                    if end > MAX_NAME_BYTES {
                        return Err(format!("KabelSalat names exceed {MAX_NAME_BYTES} bytes"));
                    }
                    self.names[names..end].copy_from_slice(name.as_bytes());
                    node.auxiliary = names as u16;
                    node.value = end as f64;
                    names = end;
                }
                Op::Cc => {
                    let Some(&index) = source.inputs.first() else {
                        continue;
                    };
                    if graph[index].kind != "n" {
                        continue;
                    }
                    node.op = match graph[index].value.as_str() {
                        Some("mouseX") => Op::MouseX,
                        Some("mouseY") => Op::MouseY,
                        Some(_) => {
                            node.auxiliary = index as u16;
                            Op::NamedControl
                        }
                        None => Op::Cc,
                    };
                }
                Op::Delay if source.inputs.len() > 2 => {
                    let id = &graph[source.inputs[2]];
                    if id.kind != "n" || source.inputs.len() != 3 {
                        return Err(
                            "KabelSalat delay expects one constant number or string as its ID"
                                .into(),
                        );
                    }
                }
                _ => {}
            }
        }
        Ok(())
    }
}
