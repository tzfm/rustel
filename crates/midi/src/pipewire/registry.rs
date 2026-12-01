/*
registry.rs - MIDI ports of the PipeWire registry
Copyright (C) 2026 Rustel contributors

This program is free software: you can redistribute it and/or modify it under
the terms of the GNU Affero General Public License as published by the Free
Software Foundation, either version 3 of the License, or (at your option) any
later version.
*/

//! The nodes and MIDI ports that the registry publishes, and which of them a
//! score may use.
//!
//! The registry publishes a fixed set of properties. A custom property or
//! `factory.name` never reaches another client.

use std::collections::BTreeMap;

use super::abi::{PW_TYPE_INTERFACE_NODE, PW_TYPE_INTERFACE_PORT, SpaDict, dict_get};
use crate::{PortDirection, is_internal_port_name};

/// The node name of every Rustel endpoint.
pub(super) const NODE_NAME: &str = "rustel";

/// One PipeWire MIDI port.
#[derive(Clone, Debug, Eq, PartialEq)]
pub(crate) struct PipeWirePort {
    pub node_id: u32,
    pub port_id: u32,
    pub name: String,
}

struct RawPort {
    node_id: u32,
    name: String,
    alias: String,
    object_path: String,
    direction: String,
}

/// A snapshot of the registry, by global id.
#[derive(Default)]
pub(crate) struct Registry {
    nodes: BTreeMap<u32, String>,
    ports: BTreeMap<u32, RawPort>,
}

impl Registry {
    /// Record a global of the registry.
    ///
    /// # Safety
    /// `props` must be null or point to a valid dictionary.
    pub(super) unsafe fn add(&mut self, id: u32, kind: &str, props: *const SpaDict) {
        let text = |key| {
            unsafe { dict_get(props, key) }
                .unwrap_or_default()
                .to_owned()
        };
        if kind == PW_TYPE_INTERFACE_NODE {
            self.nodes.insert(id, text("node.name"));
        } else if kind == PW_TYPE_INTERFACE_PORT
            && is_raw_midi_format(&text("format.dsp"))
            && let Ok(node_id) = text("node.id").parse()
        {
            let port = RawPort {
                node_id,
                name: text("port.name"),
                alias: text("port.alias"),
                object_path: text("object.path"),
                direction: text("port.direction"),
            };
            self.ports.insert(id, port);
        }
    }

    pub(super) fn remove(&mut self, id: u32) {
        self.nodes.remove(&id);
        self.ports.remove(&id);
    }

    pub(super) fn port_of_node(&self, node_id: u32) -> Option<u32> {
        self.ports
            .iter()
            .find(|(_, port)| port.node_id == node_id)
            .map(|(&id, _)| id)
    }

    /// The ports Rustel can send to or listen to, in registry order.
    ///
    /// The ALSA sequencer lists the bridge's ports itself, so they count only
    /// when `include_bridge` says it is missing. Other `Midi/Bridge` nodes,
    /// such as Bluetooth MIDI, are not in the sequencer.
    pub(crate) fn visible(
        &self,
        direction: PortDirection,
        include_bridge: bool,
    ) -> Vec<PipeWirePort> {
        let wanted = match direction {
            PortDirection::Output => "in",
            PortDirection::Input => "out",
        };
        self.ports
            .iter()
            .filter(|(_, port)| port.direction == wanted)
            .filter_map(|(&port_id, port)| {
                let node = self.nodes.get(&port.node_id).map_or("", String::as_str);
                let bridged = node == "Midi-Bridge" || port.object_path.starts_with("alsa:seq:");
                let internal = node == NODE_NAME && is_internal_port_name(&port.name);
                if internal || (bridged && !include_bridge) {
                    return None;
                }
                let name = if !node.is_empty() && !port.name.is_empty() {
                    format!("{node}:{}", port.name)
                } else if !port.alias.is_empty() {
                    port.alias.clone()
                } else {
                    port.name.clone()
                };
                (!name.is_empty()).then_some(PipeWirePort {
                    node_id: port.node_id,
                    port_id,
                    name,
                })
            })
            .collect()
    }
}

fn is_raw_midi_format(format: &str) -> bool {
    let format = format.to_ascii_lowercase();
    format.contains("midi") && !format.contains("ump")
}

#[cfg(test)]
pub(super) mod tests {
    use std::ffi::CString;

    use super::super::abi::SpaDictItem;
    use super::*;

    /// Call `read` with `pairs` as the C dictionary that PipeWire passes.
    pub(in super::super) fn with_dict<T>(
        pairs: &[(&str, &str)],
        read: impl FnOnce(*const SpaDict) -> T,
    ) -> T {
        let text = |value: &str| CString::new(value).expect("no NUL");
        let owned: Vec<_> = pairs.iter().map(|(k, v)| (text(k), text(v))).collect();
        let items: Vec<_> = owned
            .iter()
            .map(|(key, value)| SpaDictItem {
                key: key.as_ptr(),
                value: value.as_ptr(),
            })
            .collect();
        read(&SpaDict {
            flags: 0,
            n_items: items.len() as u32,
            items: items.as_ptr(),
        })
    }

    fn add(registry: &mut Registry, id: u32, kind: &str, props: &[(&str, &str)]) {
        with_dict(props, |dict| unsafe { registry.add(id, kind, dict) });
    }

    fn add_node(registry: &mut Registry, id: u32, name: &str, class: &str) {
        let props = [("node.name", name), ("media.class", class)];
        add(registry, id, PW_TYPE_INTERFACE_NODE, &props);
    }

    fn add_port(registry: &mut Registry, id: u32, node: &str, name: &str, way: &str, path: &str) {
        let props = [
            ("format.dsp", "8 bit raw midi"),
            ("node.id", node),
            ("port.name", name),
            ("port.direction", way),
            ("object.path", path),
        ];
        add(registry, id, PW_TYPE_INTERFACE_PORT, &props);
    }

    fn names(registry: &Registry, direction: PortDirection, bridge: bool) -> Vec<String> {
        registry
            .visible(direction, bridge)
            .into_iter()
            .map(|port| port.name)
            .collect()
    }

    #[test]
    fn only_alsa_bridge_ports_and_internal_endpoints_are_hidden() {
        let mut registry = Registry::default();
        add_node(&mut registry, 10, "Midi-Bridge", "Midi/Bridge");
        add_node(&mut registry, 20, "bluez_midi.keys", "Midi/Bridge");
        add_node(&mut registry, 30, "fluidsynth-midi", "");
        add_node(&mut registry, 40, "rustel", "");
        add_node(&mut registry, 50, "rustel", "");
        let path = "alsa:seq:default:client_129:playback_0";
        add_port(&mut registry, 11, "10", "aseqdump", "in", path);
        add_port(&mut registry, 21, "20", "in", "in", "");
        add_port(&mut registry, 31, "30", "midi_00", "in", "");
        add_port(&mut registry, 41, "40", "rustel-pad-in: keys", "in", "");
        add_port(&mut registry, 42, "40", "rustel-out: synth", "out", "");
        add_port(&mut registry, 51, "50", "mybus", "out", "");
        let audio = [
            ("format.dsp", "32 bit float mono audio"),
            ("node.id", "30"),
            ("port.direction", "in"),
        ];
        add(&mut registry, 61, PW_TYPE_INTERFACE_PORT, &audio);

        let native = ["bluez_midi.keys:in", "fluidsynth-midi:midi_00"];
        assert_eq!(names(&registry, PortDirection::Output, false), native);
        assert_eq!(
            names(&registry, PortDirection::Output, true),
            ["Midi-Bridge:aseqdump", native[0], native[1]]
        );
        assert_eq!(
            names(&registry, PortDirection::Input, false),
            ["rustel:mybus"]
        );

        registry.remove(21);
        assert_eq!(names(&registry, PortDirection::Output, false), [native[1]]);
    }
}
