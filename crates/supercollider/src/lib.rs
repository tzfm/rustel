//! Native SuperCollider (`sclang`) parser, UGen graph compiler, DSP foundation,
//! and reference catalogue for Rustel.
//!
//! This crate is optional and gated behind the `supercollider` Cargo feature on
//! host crates (`rustel-score`, `rustel-transpiler`, `rustel-jsruntime`,
//! `rustel-runtime`, `rustel-studio`, and `rustel`).

pub mod ast;
pub mod compile;
pub mod lexer;
pub mod parser;
pub mod reference;
pub mod ugen;

pub use compile::{CompiledProgram, compile, compile_program};
pub use lexer::{Diagnostic, MAX_SOURCE_BYTES, Span};
pub use parser::parse;
pub use reference::{KEYWORDS, REFERENCE_ENTRIES, SCORE_ENTRY_REFERENCES, UGEN_NAMES};
pub use ugen::{DspGraph, EnvShape, MAX_GRAPH_NODES, Rate, SynthDef, SynthGraph, UgenNode, UgenOp};
