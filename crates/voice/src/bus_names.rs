//! Bus names: `bus("drums")` beside `bus(1)`.

use std::sync::Mutex;

use rustel_audio::MAX_BUSES;

/// Maps bus names to the bus slots of one host.
///
/// A number selects its own slot. A name takes the highest slot that no
/// number and no other name holds. With no free slot it takes the slot used
/// longest ago, from another name or from a number that only earlier scores
/// used. Two sends share a slot only when more names and numbers play
/// together than there are slots.
#[derive(Debug, Default)]
pub struct BusNames {
    slots: Mutex<Slots>,
}

#[derive(Debug, Default)]
struct Slots {
    claims: [Option<Claim>; MAX_BUSES],
    /// Counts the lookups of names and numbers.
    lookups: u64,
    /// The count when the newest score began.
    score_began: u64,
}

#[derive(Debug)]
struct Claim {
    /// `None` for the number of the slot.
    name: Option<Box<str>>,
    /// The count of the last lookup.
    used: u64,
}

impl BusNames {
    /// A new score begins. The numbers used until now keep their slots only
    /// while no name needs one, or when the new score uses them too.
    pub fn begin_score(&self) {
        let mut slots = self.slots.lock().expect("bus names");
        slots.score_began = slots.lookups;
    }

    /// Keep `slot` for the bus number of the same value. A name in that slot
    /// takes a new slot at its next lookup.
    pub fn number(&self, slot: u8) {
        let mut slots = self.slots.lock().expect("bus names");
        slots.lookups += 1;
        let used = slots.lookups;
        if let Some(claim) = slots.claims.get_mut(usize::from(slot)) {
            *claim = Some(Claim { name: None, used });
        }
    }

    /// The slot of `name`, or `None` when the numbers of this score hold
    /// every slot.
    pub fn name(&self, name: &str) -> Option<u8> {
        let mut slots = self.slots.lock().expect("bus names");
        slots.lookups += 1;
        let used = slots.lookups;
        let claims = &slots.claims;
        let held = claims
            .iter()
            .position(|claim| claim.as_ref().and_then(|claim| claim.name.as_deref()) == Some(name));
        let oldest = || {
            let claimed = claims.iter().enumerate();
            claimed
                .filter_map(|(slot, claim)| Some((claim.as_ref()?, slot)))
                .filter(|(claim, _)| claim.name.is_some() || claim.used <= slots.score_began)
                .min_by_key(|(claim, _)| claim.used)
                .map(|(_, slot)| slot)
        };
        let slot = held
            .or_else(|| claims.iter().rposition(Option::is_none))
            .or_else(oldest)?;
        slots.claims[slot] = Some(Claim {
            name: Some(name.into()),
            used,
        });
        Some(slot as u8)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_name_keeps_its_slot_and_stays_off_numbered_slots() {
        let names = BusNames::default();
        names.number(15);
        assert_eq!(names.name("move_0"), Some(14));
        assert_eq!(names.name("drift_0"), Some(13));
        assert_eq!(names.name("move_0"), Some(14));
        // A number takes its slot from a name.
        names.number(14);
        assert_eq!(names.name("move_0"), Some(12));
    }

    #[test]
    fn a_full_table_reuses_the_slot_of_the_name_used_longest_ago() {
        let names = BusNames::default();
        for index in 0..MAX_BUSES {
            names.name(&format!("old_{index}"));
        }
        // `old_0` holds slot 15. Every other name is newer after this lookup.
        for index in 1..MAX_BUSES {
            names.name(&format!("old_{index}"));
        }
        assert_eq!(names.name("new"), Some(15));

        let numbers = BusNames::default();
        for slot in 0..MAX_BUSES {
            numbers.number(slot as u8);
        }
        assert_eq!(numbers.name("new"), None);
        // The next score plays number 0 and not the others.
        numbers.begin_score();
        numbers.number(0);
        assert_eq!(numbers.name("new"), Some(1));
    }
}
