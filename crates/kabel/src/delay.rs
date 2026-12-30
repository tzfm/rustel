//! Live graph changes can hand a delay to the next patch in the same lane.
use super::{Graph, MAX_NODES, Op, Program};

#[derive(PartialEq)]
enum Id<'a> {
    Number(f64),
    Name(&'a [u8]),
}

impl Program {
    /// Whether a delay requests its previous history on a live edit.
    #[must_use]
    pub fn has_named_delays(&self) -> bool {
        self.named_delays
    }

    pub(super) fn index_delays(&mut self) {
        let any = self.named_delays().next().is_some();
        self.named_delays = any;
    }

    fn named_delays(&self) -> impl Iterator<Item = (usize, Id<'_>)> {
        self.nodes[..usize::from(self.graph_count)]
            .iter()
            .filter_map(|node| {
                if node.op != Op::Delay || node.len < 3 {
                    return None;
                }
                let source = self.inputs[usize::from(node.start) + 2];
                let value = &self.nodes[usize::from(source)];
                let id = match value.op {
                    Op::Name if !self.name(value).is_empty() => Id::Name(self.name(value)),
                    Op::Constant if value.value != 0.0 => Id::Number(value.value),
                    _ => return None,
                };
                Some((usize::from(node.auxiliary), id))
            })
    }
}

impl Graph {
    /// Whether this patch can take delay history on a live edit.
    #[must_use]
    pub fn has_named_delays(&self) -> bool {
        self.program.has_named_delays()
    }

    /// At takeover, move matching rings from a retiring patch into a fresh
    /// one. Channel expansion repeats an ID, so pair them in graph order.
    pub fn take_named_delays(&mut self, old: &mut Self) {
        if !self.has_named_delays()
            || !old.has_named_delays()
            || self.sample_rate != old.sample_rate
        {
            return;
        }
        let mut taken = [false; MAX_NODES];
        for (next, id) in self.program.named_delays() {
            if let Some((index, _)) = old
                .program
                .named_delays()
                .find(|(i, old_id)| !taken[*i] && *old_id == id)
            {
                std::mem::swap(&mut self.delays[next], &mut old.delays[index]);
                taken[index] = true;
            }
        }
    }
}
