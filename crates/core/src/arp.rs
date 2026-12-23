/*
arp.rs - the order in which `arp` plays the voices of a chord
Copyright (C) 2026 Rustel contributors

This program is free software: you can redistribute it and/or modify it under
the terms of the GNU Affero General Public License as published by the Free
Software Foundation, either version 3 of the License, or (at your option) any
later version.
*/

use crate::{Value, js_index};

/// What one value of the index pattern asks of a chord.
pub(crate) enum Arp {
    /// This voice, for as long as the value lasts.
    Voice(usize),
    /// These voices in turn, spread evenly over the length of the chord.
    Run(Vec<usize>),
}

impl Arp {
    /// Reads `value` for a chord of `voices` voices, or says what `arp` takes.
    pub(crate) fn of(value: &Value, voices: usize) -> Result<Self, String> {
        if let Some(voice) = js_index(value, voices) {
            return Ok(Self::Voice(voice));
        }
        value
            .as_str()
            .and_then(|mode| run(mode, voices))
            .map(Self::Run)
            .ok_or_else(|| {
                format!(
                    "arp takes voice numbers such as \"0 1 2\", or a mode: up, down, updown, \
                     downup, up&down, down&up, converge, diverge, disconverge, pinkyup, \
                     pinkyupdown, thumbup, thumbupdown. It has no {}",
                    value.show()
                )
            })
    }
}

/// The voices that `mode` plays, lowest number first in `up`.
fn run(mode: &str, voices: usize) -> Option<Vec<usize>> {
    let up = || (0..voices).collect::<Vec<_>>();
    let down = || (0..voices).rev().collect::<Vec<_>>();
    let run = match mode {
        "up" => up(),
        "down" => down(),
        "updown" => round_trip(up()),
        "downup" => round_trip(down()),
        "up&down" => there_and_back(up()),
        "down&up" => there_and_back(down()),
        "converge" => converge(voices),
        "diverge" => converge(voices).into_iter().rev().collect(),
        "disconverge" => {
            let mut run = there_and_back(converge(voices));
            run.remove(voices);
            run
        }
        "pinkyup" => pinky_up(voices),
        "pinkyupdown" => round_trip(pinky_up(voices)),
        "thumbup" => thumb_up(voices),
        "thumbupdown" => round_trip(thumb_up(voices)),
        _ => return None,
    };
    // A lone voice has no other to alternate with, so every mode plays it.
    Some(if voices == 1 { vec![0] } else { run })
}

/// Forward and backward. Both turning points play twice when it repeats.
fn there_and_back(mut run: Vec<usize>) -> Vec<usize> {
    run.extend_from_within(..);
    let turn = run.len() / 2;
    run[turn..].reverse();
    run
}

/// Forward and backward. Each turning point plays once.
fn round_trip(run: Vec<usize>) -> Vec<usize> {
    let mut trip = there_and_back(run);
    trip.pop();
    if !trip.is_empty() {
        trip.remove(trip.len() / 2);
    }
    trip
}

/// The outer voices first, then inward.
fn converge(voices: usize) -> Vec<usize> {
    (0..voices)
        .map(|step| match step % 2 {
            0 => step / 2,
            _ => voices - 1 - step / 2,
        })
        .collect()
}

/// Each lower voice with the top one after it.
fn pinky_up(voices: usize) -> Vec<usize> {
    let top = voices.saturating_sub(1);
    (0..top).flat_map(|voice| [voice, top]).collect()
}

/// Each higher voice with the bottom one before it.
fn thumb_up(voices: usize) -> Vec<usize> {
    (1..voices).flat_map(|voice| [0, voice]).collect()
}
