//! Exercise the actual Unix keyboard decoder on every CI host, including Windows.
//! The terminal_decoder integration test supplies Cargo's resolved source.
//! Only the event types and raw-mode query are adapted; no parser code is copied.

#[allow(dead_code)]
mod event {
    pub use crossterm::event::*;

    #[derive(Debug, Clone, PartialEq)]
    pub enum InternalEvent {
        Event(Event),
        CursorPosition(u16, u16),
        KeyboardEnhancementFlags(KeyboardEnhancementFlags),
        PrimaryDeviceAttributes,
    }

    pub mod internal {
        pub use super::InternalEvent;
    }

    pub mod sys {
        pub mod unix {
            // Upstream code has its own feature gates and lint conventions.
            #[allow(unexpected_cfgs, clippy::all)]
            pub mod parse {
                include!(env!("RUSTEL_CROSSTERM_PARSER"));
            }
        }
    }
}

mod terminal {
    pub mod sys {
        pub fn is_raw_mode_enabled() -> bool {
            false
        }
    }
}

use event::sys::unix::parse::parse_event;
use event::{Event, InternalEvent, KeyEvent};

pub fn decoded_key(bytes: &[u8]) -> KeyEvent {
    let parsed = parse_event(bytes, false).unwrap_or_else(|error| panic!("{bytes:?}: {error}"));
    let Some(InternalEvent::Event(Event::Key(event))) = parsed else {
        panic!("{bytes:?}: expected a key, got {parsed:?}");
    };
    event
}
