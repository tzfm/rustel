//! Native SuperCollider (`sclang`) parser, UGen graph compiler, allocation-free
//! native DSP engine, Pattern runtime, server node tree, JITLib proxies,
//! MIDI/OSC bridge specs, and Studio reference catalogue for Rustel.
//!
//! This crate is optional and gated behind the `supercollider` Cargo feature on
//! host crates (`rustel-score`, `rustel-runtime`, `rustel-studio`, and `rustel`).

pub mod ast;
pub mod compile;
pub mod dsp;
pub mod event_tree;
pub mod jitlib;
pub mod lexer;
pub mod parser;
pub mod pattern;
pub mod reference;
pub mod server;
pub mod tuning;
pub mod ugen;
mod ugen_compile;
mod units;

pub use compile::{
    CompiledProgram, compile, compile_inline_synthdefs, compile_program, join_inline_sources,
};
pub use dsp::{
    BusMatrix, CONTROL_BLOCK_SIZE, DspGraph, MAX_AUDIO_BUSES, MAX_CONTROL_BUSES, MAX_POLY_VOICES,
    PLUGIN_ID, PersistentNodeSpec, ScBuffer, ScProgramSpec, ScVoiceEngine,
};
pub use event_tree::{EventPattern, KeyOp, Parts};
pub use jitlib::{
    JitState, MidiDefKind, MidiDefSpec, MidiOutHandle, NdefEntry, NetAddrHandle, OscDefSpec,
};
pub use lexer::{Diagnostic, MAX_SOURCE_BYTES, Span};
pub use parser::parse;
pub use pattern::{EventPatternSpec, MaterializedEvent, PatRng, PatVal, ValueStream};
pub use reference::{
    KEYWORDS, METHOD_NAMES, REFERENCE_ENTRIES, SCORE_ENTRY_REFERENCES, UGEN_NAMES,
};
pub use server::{
    AddAction, BufferRequest, BusHandle, GroupHandle, ScScale, ScTuning, ServerState,
    SynthNodeHandle,
};
pub use ugen::{
    BusOutMode, DemandSpec, EnvCurve, EnvParam, EnvShape, KlankMode, MAX_GRAPH_NODES, Rate,
    SynthDef, SynthGraph, UgenNode, UgenOp,
};
