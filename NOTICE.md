# Third-party licenses

The tables list the 691 third-party packages that Cargo resolves for the
workspace with all features enabled. They include build and test dependencies
and packages for other platforms. Regenerate the tables when the graph
changes. Maintain source and asset attributions by hand.

This project is AGPL-3.0-or-later (see `LICENSE`). Include this notice
with any binary built from this tree.

## Licenses that place obligations beyond attribution

Every package here is compatible with AGPL-3.0-or-later, but each carries
a condition a release must satisfy:

- **audio_thread_priority 0.38.0** - MPL-2.0 - https://github.com/mozilla/audio_thread_priority
- **mp3lame-encoder 0.2.4** - LGPL-3.0 - https://github.com/DoumanAsh/mp3lame-encoder
- **mp3lame-sys 0.1.11** - LGPL-3.0 - https://github.com/DoumanAsh/mp3lame-sys
- **opuscule 0.2.1** - MPL-2.0 - https://codeberg.org/jojo-laplace/opuscule
- **serialport 4.9.0** - MPL-2.0 - https://github.com/serialport/serialport-rs
- **symphonia 0.5.5** - MPL-2.0 - https://github.com/pdeljanov/Symphonia
- **symphonia-bundle-mp3 0.5.5** - MPL-2.0 - https://github.com/pdeljanov/Symphonia
- **symphonia-codec-aac 0.5.5** - MPL-2.0 - https://github.com/pdeljanov/Symphonia
- **symphonia-codec-vorbis 0.5.5** - MPL-2.0 - https://github.com/pdeljanov/Symphonia
- **symphonia-core 0.5.5** - MPL-2.0 - https://github.com/pdeljanov/Symphonia
- **symphonia-format-isomp4 0.5.5** - MPL-2.0 - https://github.com/pdeljanov/Symphonia
- **symphonia-format-mkv 0.5.5** - MPL-2.0 - https://github.com/pdeljanov/Symphonia
- **symphonia-format-ogg 0.5.5** - MPL-2.0 - https://github.com/pdeljanov/Symphonia
- **symphonia-metadata 0.5.5** - MPL-2.0 - https://github.com/pdeljanov/Symphonia
- **symphonia-utils-xiph 0.5.5** - MPL-2.0 - https://github.com/pdeljanov/Symphonia

- **LGPL-3.0** (statically linked): AGPL-3.0-or-later is a compatible
  outbound licence, but LGPL-3.0 §4 also requires that a recipient be able
  to relink the work against a modified version of the library. Shipping
  the Corresponding Source for the whole binary satisfies this; shipping
  only the notice does not.
- **MPL-2.0**: §3.3 permits distributing a Larger Work under a Secondary
  License, and §1.12 names AGPL-3.0 as one - provided the covered files do
  not carry the Exhibit B "Incompatible With Secondary Licenses" notice.
  Verified 2026-08-20 for `opuscule` and the `symphonia` crates,
  2026-08-26 for `serialport` and 2026-10-19 for `audio_thread_priority`:
  no source file carries it (the only matches are the boilerplate licence
  text itself). Their own file-level MPL terms continue to apply to those files.

## Scope of this file

This is the attribution notice. Distributing a binary also requires the
Corresponding Source for the statically linked LGPL components, per the
relink requirement above.

The generated tables below describe the resolved **all-features** graph. It
covers the complete default product, including Studio, Hydra, serial and MIDI,
plus opt-in instrumentation that adds no third-party dependency. A lean
`--no-default-features` build uses a subset of this table. The graphics and
camera bindings are Rust wrappers; operating-system graphics and capture
engines are not distributed here.

## Adapted source code

Rustel began as a port of [Strudel](https://strudel.cc). Adapted pattern
operations, signals, musical helpers, source transforms and output mappings
retain Strudel attribution in their source files. Original Rustel code and
additions are Copyright (C) 2026 Rustel contributors. The combined project is
distributed under AGPL-3.0-or-later; the notices below also apply to the
identified portions.

"Rustel contributors" includes tzfm (also known as undefined_aeon) and other
authors of original Rustel contributions. Each contributor retains copyright
in their own work; this collective credit does not transfer ownership.

- **rquickjs 0.9.0 allocator** - MIT, Copyright (c) 2020 Mees Delzenne.
  The allocation layout and pointer handling in `crates/jsruntime/src/alloc.rs`
  are adapted from `core/src/allocator/rust.rs` in the 0.9.0 release. That
  package records revision `d4a6b2aa3c6bba0448ac54209dfec44f310e276f` with
  local changes. Heap budgeting and refusal tracking are Rustel additions.
  The original notice is preserved in
  [crates/jsruntime/LICENSE-rquickjs](crates/jsruntime/LICENSE-rquickjs).

- **Tonal** - MIT, Copyright (c) 2015 danigb.
  `crates/core/src/tonaljs.rs` ports the pitch algebra from @tonaljs 4.10.0;
  `crates/core/src/tonaljs_scales.rs` contains its generated scale dictionary.
  See [crates/core/LICENSE-tonal](crates/core/LICENSE-tonal).

- **KabelSalat** - AGPL-3.0-or-later, by Felix Roos.
  `crates/jsruntime/src/install/kabelsalat/` ports the graph and library
  modules from [KabelSalat](https://codeberg.org/froos/kabelsalat), revision
  `d114e806b6fd8ca948f19613db2cf787e4dcd1d6`. `crates/kabel/` adapts its graph
  operations and audio processors to Rust. The graph compiler, module wiring
  and bounded graph serialization are implemented in Rust. See
  [crates/jsruntime/LICENSE-kabelsalat](crates/jsruntime/LICENSE-kabelsalat).
  The scores in `crates/runtime/tests/e2e/scores/corpus/kabelsalat/` adapt
  examples from the same revision under the same licence. Each score credits
  its author and records its source and changes.

- **fdlibm and V8** - Sun's permissive fdlibm notice and V8's BSD-3-Clause
  license. `crates/core/src/fdlibm.rs` adapts Sun's routines as implemented in
  V8's `src/base/ieee754.cc`. The original Sun and V8 copyright and permission
  notices are preserved in
  [crates/core/LICENSE-fdlibm-v8](crates/core/LICENSE-fdlibm-v8).

- **Tune.js** - MIT, by Andrew Bernstein and Ben Taylor; archive copyright
  2003-2010 Victor Cerullo. `crates/core/src/tune.rs` and the frequency tables
  in `crates/core/data/tuning_list.json.gz` come through Strudel's
  `packages/xen/tunejs.js` (Copyright (C) 2022 Strudel contributors, AGPL-3.0-or-later).
  Tune.js credits the Scala tuning archive and Cerullo's Microtuner files.
  See [crates/core/LICENSE-tunejs](crates/core/LICENSE-tunejs).

- **Voicing helpers and dictionaries** - `crates/core/src/voicings.rs`
  adapts Strudel's `packages/tonal/voicings.mjs` and `tonleiter.mjs` under
  AGPL-3.0-or-later, along with helpers from Felix Roos's `chord-voicings` 0.0.1,
  whose package metadata declares ISC. See
  [crates/core/LICENSE-chord-voicings](crates/core/LICENSE-chord-voicings).
  `crates/core/assets/voicing-dicts.json` and `voicing-registry.json` preserve
  Strudel's dictionaries and registration data. The `ireal` and `ireal-ext`
  tables originate in Strudel's `packages/tonal/ireal.mjs`, which links a
  [voicing explorer](https://codesandbox.io/s/voicing-explorer-ireal-47tkx5?file=/src/ireal.js:0-16036)
  and [MIDI scraper](https://codesandbox.io/s/ireal-midi-scraper-2-gjz2mr?file=/src/index.js).
  These tables come from Strudel's AGPL-3.0-or-later tonal package. The linked
  sources' generation details and any separate terms for their inputs have
  not been independently verified.

## Csound

`crates/csound/src/presets.orc` adapts the instruments and `keymap` opcode from
[Strudel's Csound presets](https://github.com/tidalcycles/strudel/blob/7f02baf93b46b6a5062d5472f9d70887a9c634d0/packages/csound/presets.orc),
under AGPL-3.0-or-later. The Rust host loads a separately installed
[Csound](https://github.com/csound/csound) library, under LGPL-2.1-or-later.
Rustel does not bundle that library.

## VST3 interfaces

The plugin host in `crates/vst3` talks to plugins through the `vst3` crate.
Its bindings are generated from the interface headers of the VST 3.8.0 SDK,
Copyright (c) Steinberg Media Technologies GmbH, under the MIT license. VST
is a registered trademark of Steinberg Media Technologies GmbH. Rustel ships
no plugin and no part of the SDK other than these interface definitions.

## Extension source permissions

`crates/ext/src/switch_angel/` is a native Rust adaptation of Switch Angel's
[prebake.strudel](https://github.com/switchangel/strudel-scripts/blob/main/prebake.strudel),
including chord data and synthesizer presets. The adapted source is Git blob
`e85abf952bf718d2ee8bb4e78a074bede21ea328` (the file blob, not a commit).
Existing credits stay, including Glossing's contributions, which that file
attributes to <https://codeberg.org/glossing/Strudel_Scripts>.

Use of these adaptations has been granted under the same licence as
[Strudel](https://strudel.cc): AGPL-3.0-or-later.

The separate `pad` asset license below does not cover these scripts.

## Fetched assets

Not Cargo dependencies, so no generator will list them. Maintained by hand.

- **hydra-synth 1.4.0** - AGPL-3.0 - https://github.com/ojack/hydra-synth.
  The library itself is not used, fetched or shipped. The `rustel-hydra`
  package (https://github.com/tzfm/rustel-hydra), which the default build
  links, contains its GLSL: `src/glsl/table.rs` holds the 52 shader function
  bodies from `src/glsl/glsl-functions.js`, character for character,
  generated from that file rather than retyped, and `src/glsl/compose.rs` is
  a port of its `generate-glsl.js`. That makes the package a derivative work
  of hydra-synth, which is why its licence sits in the package's
  `LICENSE-hydra-synth`, the same AGPL-3.0 text as this project's `LICENSE`,
  and why the attribution stays whether or not any JavaScript does. AGPL-3.0
  is this project's own outbound licence, so the combination raises no
  condition beyond the source-availability one that already applies.

- **switchangel/pad** - Unlicense (public domain) -
  https://github.com/switchangel/pad. Five pad recordings by Switch Angel,
  shipped as the `swpad` bank and fetched on demand rather than bundled. The
  manifest and the audio are both pinned to commit `4f1b7bbd` rather than to a
  branch: a manifest whose bytes change under its recorded hash stops the
  whole default library from loading, and a personal repository's default
  branch can change at any time. This asset license does not cover the
  script adaptations described under "Extension source permissions" above.

- **Adventure Kid Waveforms** - CC0 1.0 - by Kristoffer Ekstrand,
  https://github.com/KristofferKarlAxelEkstrand/AKWF-FREE. 4,221 single-cycle
  waveforms in 64 `wt_` banks, fetched on demand from
  https://github.com/tzfm/akwf-waveforms, which is built from AKWF-FREE
  commit `8de90bf9` and lowered by 6 dB. Manifest and audio are pinned to
  commit `4630e06f`, for the reason given for `switchangel/pad`. The banks,
  and the order within each, follow Dough-Waveforms
  (`samples('bubo:waveforms')` on strudel.cc), so `wt_dbass:12` is the same
  waveform in both. Dough-Waveforms itself carries no licence and is not
  shipped. Its `wt_vgame` is left out, because strudel.cc's uzu-wavetables
  already defines that name.

## License totals

| Count | License |
| ---: | :--- |
| 290 | MIT OR Apache-2.0 |
| 177 | MIT |
| 29 | Apache-2.0 OR MIT |
| 29 | MIT/Apache-2.0 |
| 24 | Apache-2.0 |
| 18 | Unicode-3.0 |
| 18 | Zlib OR Apache-2.0 OR MIT |
| 13 | MPL-2.0 |
| 12 | Apache-2.0/MIT |
| 7 | Apache-2.0 WITH LLVM-exception OR Apache-2.0 OR MIT |
| 7 | MIT OR Apache-2.0 OR Zlib |
| 6 | ISC |
| 6 | Unlicense OR MIT |
| 5 | BSD-3-Clause |
| 4 | BSD-2-Clause OR Apache-2.0 OR MIT |
| 3 | AGPL-3.0-or-later |
| 3 | CC0-1.0 |
| 3 | Zlib |
| 2 | (MIT OR Apache-2.0) AND Unicode-3.0 |
| 2 | BSD-2-Clause |
| 2 | BSD-2-Clause OR MIT OR Apache-2.0 |
| 2 | BSD-3-Clause OR Apache-2.0 |
| 2 | BSD-3-Clause OR MIT OR Apache-2.0 |
| 2 | BSL-1.0 |
| 2 | CDLA-Permissive-2.0 |
| 2 | LGPL-3.0 |
| 2 | MIT OR Apache-2.0 OR LGPL-2.1-or-later |
| 2 | Unlicense/MIT |
| 1 | (Apache-2.0 OR MIT) AND BSD-3-Clause |
| 1 | (MIT OR Apache-2.0) AND Unicode-DFS-2016 |
| 1 | 0BSD OR MIT OR Apache-2.0 |
| 1 | Apache-2.0 / MIT |
| 1 | Apache-2.0 AND ISC |
| 1 | Apache-2.0 AND MIT |
| 1 | Apache-2.0 OR BSL-1.0 |
| 1 | Apache-2.0 OR GPL-2.0-only |
| 1 | Apache-2.0 OR ISC OR MIT |
| 1 | Apache-2.0 WITH LLVM-exception OR BSL-1.0 |
| 1 | MIT / Apache-2.0 |
| 1 | MIT AND Unicode-DFS-2016 |
| 1 | MIT OR GPL-3.0-only |
| 1 | MIT OR MPL-2.0 |
| 1 | MIT OR Zlib OR Apache-2.0 |
| 1 | Unlicense |
| 1 | WTFPL |

## Every dependency

| Crate | Version | License |
| :--- | :--- | :--- |
| `ab_glyph_rasterizer` | 0.1.10 | Apache-2.0 |
| `ab_glyph` | 0.2.32 | Apache-2.0 |
| `adler2` | 2.0.1 | 0BSD OR MIT OR Apache-2.0 |
| `ahash` | 0.8.12 | MIT OR Apache-2.0 |
| `aho-corasick` | 1.1.5 | Unlicense OR MIT |
| `allocator-api2` | 0.2.21 | MIT OR Apache-2.0 |
| `alsa-sys` | 0.4.0 | MIT |
| `alsa` | 0.11.0 | Apache-2.0/MIT |
| `android_system_properties` | 0.1.6 | MIT OR Apache-2.0 |
| `android-activity` | 0.6.1 | MIT OR Apache-2.0 |
| `android-build` | 0.1.4 | MIT |
| `android-properties` | 0.2.2 | MIT |
| `anstream` | 1.0.0 | MIT OR Apache-2.0 |
| `anstyle-parse` | 1.0.0 | MIT OR Apache-2.0 |
| `anstyle-query` | 1.1.5 | MIT OR Apache-2.0 |
| `anstyle-wincon` | 3.0.11 | MIT OR Apache-2.0 |
| `anstyle` | 1.0.14 | MIT OR Apache-2.0 |
| `anyhow` | 1.0.104 | MIT OR Apache-2.0 |
| `approx` | 0.5.1 | Apache-2.0 |
| `arboard` | 3.6.1 | MIT OR Apache-2.0 |
| `arc-swap` | 1.9.5 | MIT OR Apache-2.0 |
| `arrayref` | 0.3.9 | BSD-2-Clause |
| `arrayvec` | 0.7.8 | MIT OR Apache-2.0 |
| `as-raw-xcb-connection` | 1.0.1 | MIT OR Apache-2.0 |
| `ash` | 0.38.0+1.3.281 | MIT OR Apache-2.0 |
| `assert_matches` | 1.5.0 | MIT/Apache-2.0 |
| `async-lock` | 3.5.0 | Apache-2.0 OR MIT |
| `async-trait` | 0.1.92 | MIT OR Apache-2.0 |
| `atomic-waker` | 1.1.2 | Apache-2.0 OR MIT |
| `atomic` | 0.6.1 | Apache-2.0/MIT |
| `atomig-macro` | 0.4.0 | MIT/Apache-2.0 |
| `atomig` | 0.4.3 | MIT/Apache-2.0 |
| `audio_thread_priority` | 0.38.0 | MPL-2.0 |
| `autocfg` | 1.5.1 | Apache-2.0 OR MIT |
| `autotools` | 0.2.7 | MIT |
| `base64-simd` | 0.8.0 | MIT |
| `base64` | 0.22.1 | MIT OR Apache-2.0 |
| `bit-set` | 0.5.3 | MIT/Apache-2.0 |
| `bit-set` | 0.8.0 | Apache-2.0 OR MIT |
| `bit-vec` | 0.6.3 | MIT/Apache-2.0 |
| `bit-vec` | 0.8.0 | Apache-2.0 OR MIT |
| `bitflags` | 1.3.2 | MIT/Apache-2.0 |
| `bitflags` | 2.13.1 | MIT OR Apache-2.0 |
| `block-buffer` | 0.10.4 | MIT OR Apache-2.0 |
| `block-buffer` | 0.12.1 | MIT OR Apache-2.0 |
| `block` | 0.1.6 | MIT |
| `block2` | 0.5.1 | MIT |
| `block2` | 0.6.2 | MIT |
| `bon-macros` | 3.10.0 | MIT OR Apache-2.0 |
| `bon` | 3.10.0 | MIT OR Apache-2.0 |
| `bumpalo` | 3.20.3 | MIT OR Apache-2.0 |
| `by_address` | 1.2.1 | MIT OR Apache-2.0 |
| `bytecount` | 0.6.9 | Apache-2.0/MIT |
| `bytemuck_derive` | 1.12.0 | Zlib OR Apache-2.0 OR MIT |
| `bytemuck` | 1.25.2 | Zlib OR Apache-2.0 OR MIT |
| `byteorder-lite` | 0.1.0 | Unlicense OR MIT |
| `byteorder` | 1.5.0 | Unlicense OR MIT |
| `bytes` | 1.12.1 | MIT |
| `calloop-wayland-source` | 0.3.0 | MIT |
| `calloop` | 0.13.0 | MIT |
| `castaway` | 0.2.4 | MIT |
| `cc` | 1.4.2 | MIT OR Apache-2.0 |
| `cesu8` | 1.1.0 | Apache-2.0/MIT |
| `cfg_aliases` | 0.2.2 | MIT |
| `cfg-if` | 1.0.4 | MIT OR Apache-2.0 |
| `chacha20` | 0.10.2 | MIT OR Apache-2.0 |
| `clap_builder` | 4.6.6 | MIT OR Apache-2.0 |
| `clap_complete` | 4.6.9 | MIT OR Apache-2.0 |
| `clap_derive` | 4.6.4 | MIT OR Apache-2.0 |
| `clap_lex` | 1.1.0 | MIT OR Apache-2.0 |
| `clap` | 4.6.6 | MIT OR Apache-2.0 |
| `clipboard-win` | 5.4.1 | BSL-1.0 |
| `codespan-reporting` | 0.12.0 | Apache-2.0 |
| `color_quant` | 1.1.0 | MIT |
| `colorchoice` | 1.0.5 | MIT OR Apache-2.0 |
| `com-scrape-types` | 0.1.1 | MIT OR Apache-2.0 |
| `combine` | 4.6.7 | MIT |
| `compact_str` | 0.10.0 | MIT |
| `compact_str` | 0.9.1 | MIT |
| `concurrent-queue` | 2.5.0 | Apache-2.0 OR MIT |
| `const-oid` | 0.10.2 | Apache-2.0 OR MIT |
| `convert_case` | 0.12.0 | MIT |
| `core-foundation-sys` | 0.8.7 | MIT OR Apache-2.0 |
| `core-foundation` | 0.10.1 | MIT OR Apache-2.0 |
| `core-foundation` | 0.9.4 | MIT OR Apache-2.0 |
| `core-graphics-types` | 0.1.3 | MIT OR Apache-2.0 |
| `core-graphics-types` | 0.2.0 | MIT OR Apache-2.0 |
| `core-graphics` | 0.23.2 | MIT OR Apache-2.0 |
| `coreaudio-rs` | 0.14.2 | MIT/Apache-2.0 |
| `coremidi-sys` | 3.2.1 | MIT |
| `coremidi` | 0.9.2 | MIT |
| `cow-utils` | 0.1.3 | MIT |
| `cpal` | 0.18.2 | Apache-2.0 |
| `cpufeatures` | 0.2.17 | MIT OR Apache-2.0 |
| `cpufeatures` | 0.3.0 | MIT OR Apache-2.0 |
| `crc32fast` | 1.5.0 | MIT OR Apache-2.0 |
| `crossbeam-channel` | 0.5.16 | MIT OR Apache-2.0 |
| `crossbeam-deque` | 0.8.7 | MIT OR Apache-2.0 |
| `crossbeam-epoch` | 0.9.20 | MIT OR Apache-2.0 |
| `crossbeam-utils` | 0.8.22 | MIT OR Apache-2.0 |
| `crossterm_winapi` | 0.9.1 | MIT |
| `crossterm` | 0.29.0 | MIT |
| `crunchy` | 0.2.4 | MIT |
| `crypto-common` | 0.1.7 | MIT OR Apache-2.0 |
| `crypto-common` | 0.2.2 | MIT OR Apache-2.0 |
| `csscolorparser` | 0.6.2 | MIT OR Apache-2.0 |
| `ctor` | 0.10.1 | Apache-2.0 OR MIT |
| `cursor-icon` | 1.2.0 | MIT OR Apache-2.0 OR Zlib |
| `darling_core` | 0.24.1 | MIT |
| `darling_macro` | 0.24.1 | MIT |
| `darling` | 0.24.1 | MIT |
| `dashmap` | 6.2.1 | MIT |
| `dasp_sample` | 0.11.0 | MIT OR Apache-2.0 |
| `data-encoding` | 2.11.1 | MIT |
| `dbus` | 0.9.12 | Apache-2.0/MIT |
| `deltae` | 0.3.2 | MIT |
| `deranged` | 0.5.8 | MIT OR Apache-2.0 |
| `digest` | 0.10.7 | MIT OR Apache-2.0 |
| `digest` | 0.11.3 | MIT OR Apache-2.0 |
| `dispatch` | 0.2.0 | MIT |
| `dispatch2` | 0.3.1 | Zlib OR Apache-2.0 OR MIT |
| `displaydoc` | 0.2.7 | MIT OR Apache-2.0 |
| `dlib` | 0.5.3 | MIT |
| `dlopen2` | 0.9.0 | MIT |
| `document-features` | 0.2.12 | MIT OR Apache-2.0 |
| `downcast-rs` | 1.2.1 | MIT/Apache-2.0 |
| `dpi` | 0.1.2 | Apache-2.0 AND MIT |
| `dragonbox_ecma` | 0.1.12 | Apache-2.0 WITH LLVM-exception OR BSL-1.0 |
| `dtor` | 0.8.1 | Apache-2.0 OR MIT |
| `either` | 1.17.0 | MIT OR Apache-2.0 |
| `encoding_rs` | 0.8.35 | (Apache-2.0 OR MIT) AND BSD-3-Clause |
| `enum-primitive-derive` | 0.3.0 | MIT |
| `equivalent` | 1.0.2 | Apache-2.0 OR MIT |
| `errno` | 0.3.14 | MIT OR Apache-2.0 |
| `error-code` | 3.4.0 | BSL-1.0 |
| `euclid` | 0.22.14 | MIT OR Apache-2.0 |
| `event-listener-strategy` | 0.5.4 | Apache-2.0 OR MIT |
| `event-listener` | 5.4.2 | Apache-2.0 OR MIT |
| `fancy-regex` | 0.11.0 | MIT |
| `fastrand` | 2.5.0 | Apache-2.0 OR MIT |
| `fdeflate` | 0.3.7 | MIT OR Apache-2.0 |
| `filedescriptor` | 0.8.3 | MIT |
| `find-msvc-tools` | 0.1.10 | MIT OR Apache-2.0 |
| `finl_unicode` | 1.4.0 | (MIT OR Apache-2.0) AND Unicode-DFS-2016 |
| `fixedbitset` | 0.4.2 | MIT/Apache-2.0 |
| `flate2` | 1.1.9 | MIT OR Apache-2.0 |
| `fnv` | 1.0.7 | Apache-2.0 / MIT |
| `foldhash` | 0.1.5 | Zlib |
| `foldhash` | 0.2.0 | Zlib |
| `font8x8` | 0.3.1 | MIT |
| `foreign-types-macros` | 0.2.4 | MIT/Apache-2.0 |
| `foreign-types-shared` | 0.3.1 | MIT/Apache-2.0 |
| `foreign-types` | 0.5.0 | MIT/Apache-2.0 |
| `form_urlencoded` | 1.2.2 | MIT OR Apache-2.0 |
| `fsevent-sys` | 4.1.0 | MIT |
| `futures-channel` | 0.3.34 | MIT OR Apache-2.0 |
| `futures-core` | 0.3.34 | MIT OR Apache-2.0 |
| `futures-executor` | 0.3.34 | MIT OR Apache-2.0 |
| `futures-io` | 0.3.34 | MIT OR Apache-2.0 |
| `futures-macro` | 0.3.34 | MIT OR Apache-2.0 |
| `futures-sink` | 0.3.34 | MIT OR Apache-2.0 |
| `futures-task` | 0.3.34 | MIT OR Apache-2.0 |
| `futures-util` | 0.3.34 | MIT OR Apache-2.0 |
| `futures` | 0.3.34 | MIT OR Apache-2.0 |
| `generic-array` | 0.14.7 | MIT |
| `gethostname` | 1.1.0 | Apache-2.0 |
| `getrandom` | 0.2.17 | MIT OR Apache-2.0 |
| `getrandom` | 0.3.4 | MIT OR Apache-2.0 |
| `getrandom` | 0.4.3 | MIT OR Apache-2.0 |
| `gif` | 0.14.2 | MIT OR Apache-2.0 |
| `gilrs-core` | 0.6.8 | Apache-2.0/MIT |
| `gilrs` | 0.11.2 | Apache-2.0/MIT |
| `gl_generator` | 0.14.0 | Apache-2.0 |
| `glob` | 0.3.4 | MIT OR Apache-2.0 |
| `glow` | 0.16.0 | MIT OR Apache-2.0 OR Zlib |
| `glutin_wgl_sys` | 0.6.1 | Apache-2.0 |
| `gpu-alloc-types` | 0.3.1 | MIT OR Apache-2.0 |
| `gpu-alloc` | 0.6.2 | MIT OR Apache-2.0 |
| `gpu-allocator` | 0.27.0 | MIT OR Apache-2.0 |
| `gpu-descriptor-types` | 0.2.0 | MIT OR Apache-2.0 |
| `gpu-descriptor` | 0.3.2 | MIT OR Apache-2.0 |
| `half` | 2.7.1 | MIT OR Apache-2.0 |
| `hashbrown` | 0.14.5 | MIT OR Apache-2.0 |
| `hashbrown` | 0.15.5 | MIT OR Apache-2.0 |
| `hashbrown` | 0.16.1 | MIT OR Apache-2.0 |
| `hashbrown` | 0.17.1 | MIT OR Apache-2.0 |
| `heck` | 0.5.0 | MIT OR Apache-2.0 |
| `hermit-abi` | 0.5.3 | MIT OR Apache-2.0 |
| `hex` | 0.4.3 | MIT OR Apache-2.0 |
| `hexf-parse` | 0.2.1 | CC0-1.0 |
| `http` | 1.6.0 | MIT OR Apache-2.0 |
| `httparse` | 1.10.1 | MIT OR Apache-2.0 |
| `hybrid-array` | 0.4.14 | MIT OR Apache-2.0 |
| `icu_collections` | 2.3.0 | Unicode-3.0 |
| `icu_locale_core` | 2.3.0 | Unicode-3.0 |
| `icu_normalizer_data` | 2.3.0 | Unicode-3.0 |
| `icu_normalizer` | 2.3.0 | Unicode-3.0 |
| `icu_properties_data` | 2.3.0 | Unicode-3.0 |
| `icu_properties` | 2.3.0 | Unicode-3.0 |
| `icu_provider` | 2.3.0 | Unicode-3.0 |
| `ident_case` | 1.0.1 | MIT/Apache-2.0 |
| `idna_adapter` | 1.2.2 | Apache-2.0 OR MIT |
| `idna` | 1.1.0 | MIT OR Apache-2.0 |
| `image-webp` | 0.2.4 | MIT OR Apache-2.0 |
| `image` | 0.25.10 | MIT OR Apache-2.0 |
| `indexmap` | 2.14.0 | Apache-2.0 OR MIT |
| `indoc` | 2.0.7 | MIT OR Apache-2.0 |
| `inotify-sys` | 0.1.8 | ISC |
| `inotify` | 0.11.5 | ISC |
| `instability` | 0.3.13 | MIT |
| `io-kit-sys` | 0.4.1 | MIT / Apache-2.0 |
| `ioctl-rs` | 0.1.6 | MIT |
| `is_terminal_polyfill` | 1.70.2 | MIT OR Apache-2.0 |
| `itertools` | 0.14.0 | MIT OR Apache-2.0 |
| `itertools` | 0.15.0 | MIT OR Apache-2.0 |
| `itoa` | 1.0.18 | MIT OR Apache-2.0 |
| `java-locator` | 0.1.9 | MIT/Apache-2.0 |
| `jni-macros` | 0.22.4 | MIT OR Apache-2.0 |
| `jni-min-helper` | 0.3.4 | MIT OR Apache-2.0 |
| `jni-sys-macros` | 0.4.1 | MIT OR Apache-2.0 |
| `jni-sys` | 0.3.1 | MIT OR Apache-2.0 |
| `jni-sys` | 0.4.1 | MIT OR Apache-2.0 |
| `jni` | 0.21.1 | MIT/Apache-2.0 |
| `jni` | 0.22.4 | MIT OR Apache-2.0 |
| `jobserver` | 0.1.35 | MIT OR Apache-2.0 |
| `js-sys` | 0.3.77 | MIT OR Apache-2.0 |
| `json-escape-simd` | 3.1.1 | MIT |
| `kasuari` | 0.4.12 | MIT OR Apache-2.0 |
| `khronos_api` | 3.1.0 | Apache-2.0 |
| `khronos-egl` | 6.0.0 | MIT/Apache-2.0 |
| `kqueue-sys` | 1.1.2 | MIT |
| `kqueue` | 1.2.1 | MIT |
| `lab` | 0.11.0 | MIT |
| `lazy_static` | 1.5.0 | MIT OR Apache-2.0 |
| `libc` | 0.2.189 | MIT OR Apache-2.0 |
| `libdbus-sys` | 0.2.7 | Apache-2.0/MIT |
| `libloading` | 0.7.4 | ISC |
| `libloading` | 0.8.9 | ISC |
| `libm` | 0.2.16 | MIT |
| `libredox` | 0.1.25 | MIT |
| `libudev-sys` | 0.1.4 | MIT |
| `line-clipping` | 0.3.8 | MIT OR Apache-2.0 |
| `linux-raw-sys` | 0.12.1 | Apache-2.0 WITH LLVM-exception OR Apache-2.0 OR MIT |
| `linux-raw-sys` | 0.4.15 | Apache-2.0 WITH LLVM-exception OR Apache-2.0 OR MIT |
| `litemap` | 0.8.3 | Unicode-3.0 |
| `litrs` | 1.0.0 | MIT OR Apache-2.0 |
| `lock_api` | 0.4.14 | MIT OR Apache-2.0 |
| `log` | 0.4.33 | MIT OR Apache-2.0 |
| `lru` | 0.18.2 | MIT |
| `mac_address` | 1.1.8 | MIT OR Apache-2.0 |
| `mach2` | 0.4.3 | BSD-2-Clause OR MIT OR Apache-2.0 |
| `mach2` | 0.6.0 | BSD-2-Clause OR MIT OR Apache-2.0 |
| `malloc_buf` | 0.0.6 | MIT |
| `md-5` | 0.11.0 | MIT OR Apache-2.0 |
| `memchr` | 2.8.3 | Unlicense OR MIT |
| `memmap2` | 0.9.12 | MIT OR Apache-2.0 |
| `memmem` | 0.1.1 | MIT/Apache-2.0 |
| `memoffset` | 0.6.5 | MIT |
| `memoffset` | 0.9.1 | MIT |
| `metal` | 0.32.0 | MIT OR Apache-2.0 |
| `micromath` | 2.1.0 | Apache-2.0 OR MIT |
| `midir` | 0.11.0 | MIT |
| `midly` | 0.5.3 | Unlicense |
| `minimal-lexical` | 0.2.1 | MIT/Apache-2.0 |
| `miniz_oxide` | 0.8.9 | MIT OR Zlib OR Apache-2.0 |
| `mio` | 1.2.2 | MIT |
| `moxcms` | 0.8.1 | BSD-3-Clause OR Apache-2.0 |
| `mp3lame-encoder` | 0.2.4 | LGPL-3.0 |
| `mp3lame-sys` | 0.1.11 | LGPL-3.0 |
| `naga` | 26.0.0 | MIT OR Apache-2.0 |
| `nasm-rs` | 0.3.2 | MIT OR Apache-2.0 |
| `ndk-context` | 0.1.1 | MIT OR Apache-2.0 |
| `ndk-sys` | 0.6.0+11769913 | MIT OR Apache-2.0 |
| `ndk` | 0.9.0 | MIT OR Apache-2.0 |
| `nix` | 0.25.1 | MIT |
| `nix` | 0.26.4 | MIT |
| `nix` | 0.29.0 | MIT |
| `nix` | 0.31.3 | MIT |
| `nom` | 7.1.3 | MIT |
| `nonmax` | 0.5.5 | MIT OR Apache-2.0 |
| `notify-types` | 2.1.0 | MIT OR Apache-2.0 |
| `notify` | 8.2.0 | CC0-1.0 |
| `num_enum_derive` | 0.7.6 | BSD-3-Clause OR MIT OR Apache-2.0 |
| `num_enum` | 0.7.6 | BSD-3-Clause OR MIT OR Apache-2.0 |
| `num_threads` | 0.1.7 | MIT OR Apache-2.0 |
| `num-bigint` | 0.5.1 | MIT OR Apache-2.0 |
| `num-complex` | 0.4.6 | MIT OR Apache-2.0 |
| `num-conv` | 0.2.2 | MIT OR Apache-2.0 |
| `num-derive` | 0.4.2 | MIT OR Apache-2.0 |
| `num-integer` | 0.1.47 | MIT OR Apache-2.0 |
| `num-traits` | 0.2.19 | MIT OR Apache-2.0 |
| `objc-sys` | 0.3.5 | MIT |
| `objc` | 0.2.7 | MIT |
| `objc2-app-kit` | 0.2.2 | MIT |
| `objc2-app-kit` | 0.3.2 | Zlib OR Apache-2.0 OR MIT |
| `objc2-audio-toolbox` | 0.3.2 | Zlib OR Apache-2.0 OR MIT |
| `objc2-av-foundation` | 0.3.2 | Zlib OR Apache-2.0 OR MIT |
| `objc2-avf-audio` | 0.3.2 | Zlib OR Apache-2.0 OR MIT |
| `objc2-cloud-kit` | 0.2.2 | MIT |
| `objc2-contacts` | 0.2.2 | MIT |
| `objc2-core-audio-types` | 0.3.2 | Zlib OR Apache-2.0 OR MIT |
| `objc2-core-audio` | 0.3.2 | Zlib OR Apache-2.0 OR MIT |
| `objc2-core-data` | 0.2.2 | MIT |
| `objc2-core-foundation` | 0.3.2 | Zlib OR Apache-2.0 OR MIT |
| `objc2-core-graphics` | 0.3.2 | Zlib OR Apache-2.0 OR MIT |
| `objc2-core-image` | 0.2.2 | MIT |
| `objc2-core-location` | 0.2.2 | MIT |
| `objc2-core-media` | 0.3.2 | Zlib OR Apache-2.0 OR MIT |
| `objc2-core-video` | 0.3.2 | Zlib OR Apache-2.0 OR MIT |
| `objc2-encode` | 4.1.0 | MIT |
| `objc2-foundation` | 0.2.2 | MIT |
| `objc2-foundation` | 0.3.2 | MIT |
| `objc2-game-controller` | 0.3.2 | Zlib OR Apache-2.0 OR MIT |
| `objc2-io-kit` | 0.3.2 | Zlib OR Apache-2.0 OR MIT |
| `objc2-io-surface` | 0.3.2 | Zlib OR Apache-2.0 OR MIT |
| `objc2-link-presentation` | 0.2.2 | MIT |
| `objc2-metal` | 0.2.2 | MIT |
| `objc2-quartz-core` | 0.2.2 | MIT |
| `objc2-quartz-core` | 0.3.2 | Zlib OR Apache-2.0 OR MIT |
| `objc2-symbols` | 0.2.2 | MIT |
| `objc2-ui-kit` | 0.2.2 | MIT |
| `objc2-uniform-type-identifiers` | 0.2.2 | MIT |
| `objc2-user-notifications` | 0.2.2 | MIT |
| `objc2` | 0.5.3 | MIT |
| `objc2` | 0.6.4 | MIT |
| `once_cell_polyfill` | 1.70.2 | MIT OR Apache-2.0 |
| `once_cell` | 1.21.4 | MIT OR Apache-2.0 |
| `opuscule` | 0.2.1 | MPL-2.0 |
| `orbclient` | 0.3.55 | MIT |
| `ordered-float` | 4.6.0 | MIT |
| `outref` | 0.5.2 | MIT |
| `owned_ttf_parser` | 0.25.1 | Apache-2.0 |
| `owo-colors` | 4.3.0 | MIT |
| `oxc_allocator` | 0.144.0 | MIT |
| `oxc_ast_macros` | 0.144.0 | MIT |
| `oxc_ast_visit` | 0.144.0 | MIT |
| `oxc_ast` | 0.144.0 | MIT |
| `oxc_codegen` | 0.144.0 | MIT |
| `oxc_data_structures` | 0.144.0 | MIT |
| `oxc_diagnostics` | 0.144.0 | MIT |
| `oxc_ecmascript` | 0.144.0 | MIT |
| `oxc_estree` | 0.144.0 | MIT |
| `oxc_index` | 5.0.0 | MIT |
| `oxc_parser` | 0.144.0 | MIT |
| `oxc_regular_expression` | 0.144.0 | MIT |
| `oxc_semantic` | 0.144.0 | MIT |
| `oxc_sourcemap` | 8.1.2 | BSD-3-Clause |
| `oxc_span` | 0.144.0 | MIT |
| `oxc_str` | 0.144.0 | MIT |
| `oxc_syntax` | 0.144.0 | MIT |
| `oxc-miette` | 4.0.0 | Apache-2.0 |
| `oxiarc-core` | 0.4.1 | Apache-2.0 |
| `oxiarc-deflate` | 0.4.1 | Apache-2.0 |
| `oximedia-capture` | 0.2.1 | Apache-2.0 |
| `oximedia-codec` | 0.2.1 | Apache-2.0 |
| `oximedia-core` | 0.2.1 | Apache-2.0 |
| `oximedia-io` | 0.2.1 | Apache-2.0 |
| `oximedia-simd` | 0.2.1 | Apache-2.0 |
| `palette_derive` | 0.7.7 | MIT OR Apache-2.0 |
| `palette_math` | 0.7.7 | MIT OR Apache-2.0 |
| `palette` | 0.7.7 | MIT OR Apache-2.0 |
| `parking_lot_core` | 0.9.12 | MIT OR Apache-2.0 |
| `parking_lot` | 0.12.5 | MIT OR Apache-2.0 |
| `parking` | 2.2.1 | Apache-2.0 OR MIT |
| `paste` | 1.0.15 | MIT OR Apache-2.0 |
| `percent-encoding` | 2.3.2 | MIT OR Apache-2.0 |
| `pest_derive` | 2.9.0 | MIT OR Apache-2.0 |
| `pest_generator` | 2.9.0 | MIT OR Apache-2.0 |
| `pest_meta` | 2.9.0 | MIT OR Apache-2.0 |
| `pest` | 2.9.0 | MIT OR Apache-2.0 |
| `phf_codegen` | 0.11.3 | MIT |
| `phf_generator` | 0.11.3 | MIT |
| `phf_generator` | 0.14.0 | MIT |
| `phf_macros` | 0.11.3 | MIT |
| `phf_macros` | 0.14.0 | MIT |
| `phf_shared` | 0.11.3 | MIT |
| `phf_shared` | 0.14.0 | MIT |
| `phf` | 0.11.3 | MIT |
| `phf` | 0.14.0 | MIT |
| `pin-project-internal` | 1.1.13 | Apache-2.0 OR MIT |
| `pin-project-lite` | 0.2.17 | Apache-2.0 OR MIT |
| `pin-project` | 1.1.13 | Apache-2.0 OR MIT |
| `pin-utils` | 0.1.0 | MIT OR Apache-2.0 |
| `pkg-config` | 0.3.33 | MIT OR Apache-2.0 |
| `plain` | 0.2.3 | MIT/Apache-2.0 |
| `png` | 0.18.1 | MIT OR Apache-2.0 |
| `polling` | 3.11.0 | Apache-2.0 OR MIT |
| `pollster` | 0.4.0 | Apache-2.0/MIT |
| `portable-atomic-util` | 0.2.7 | Apache-2.0 OR MIT |
| `portable-atomic` | 1.15.0 | Apache-2.0 OR MIT |
| `portable-pty` | 0.8.1 | MIT |
| `potential_utf` | 0.1.6 | Unicode-3.0 |
| `powerfmt` | 0.2.0 | MIT OR Apache-2.0 |
| `pp-rs` | 0.2.1 | BSD-3-Clause |
| `presser` | 0.3.1 | MIT OR Apache-2.0 |
| `prettyplease` | 0.3.0 | MIT OR Apache-2.0 |
| `primal-check` | 0.3.4 | MIT OR Apache-2.0 |
| `proc-macro-crate` | 3.5.0 | MIT OR Apache-2.0 |
| `proc-macro2` | 1.0.107 | MIT OR Apache-2.0 |
| `process_path` | 0.1.4 | MIT/Apache-2.0 |
| `profiling` | 1.0.18 | MIT OR Apache-2.0 |
| `pulseaudio` | 0.3.2 | MIT |
| `pxfm` | 0.1.30 | BSD-3-Clause OR Apache-2.0 |
| `quick-error` | 2.0.1 | MIT/Apache-2.0 |
| `quick-xml` | 0.41.0 | MIT |
| `quote` | 1.0.47 | MIT OR Apache-2.0 |
| `r-efi` | 5.3.0 | MIT OR Apache-2.0 OR LGPL-2.1-or-later |
| `r-efi` | 6.0.0 | MIT OR Apache-2.0 OR LGPL-2.1-or-later |
| `rand_core` | 0.10.1 | MIT OR Apache-2.0 |
| `rand_core` | 0.6.4 | MIT OR Apache-2.0 |
| `rand` | 0.10.4 | MIT OR Apache-2.0 |
| `rand` | 0.8.8 | MIT OR Apache-2.0 |
| `range-alloc` | 0.1.5 | MIT OR Apache-2.0 |
| `ratatui-core` | 0.1.2 | MIT |
| `ratatui-crossterm` | 0.1.2 | MIT |
| `ratatui-termina` | 0.1.0 | MIT |
| `ratatui-termwiz` | 0.1.2 | MIT |
| `ratatui-widgets` | 0.3.2 | MIT |
| `ratatui` | 0.30.2 | MIT |
| `rav1d` | 1.1.0 | BSD-2-Clause |
| `raw-cpuid` | 11.6.0 | MIT |
| `raw-window-handle` | 0.6.2 | MIT OR Apache-2.0 OR Zlib |
| `rayon-core` | 1.13.0 | MIT OR Apache-2.0 |
| `rayon` | 1.12.0 | MIT OR Apache-2.0 |
| `redox_syscall` | 0.4.1 | MIT |
| `redox_syscall` | 0.5.18 | MIT |
| `redox_syscall` | 0.9.5 | MIT |
| `regex-automata` | 0.4.18 | MIT OR Apache-2.0 |
| `regex-syntax` | 0.8.11 | MIT OR Apache-2.0 |
| `regex` | 1.13.1 | MIT OR Apache-2.0 |
| `relative-path` | 2.0.1 | MIT OR Apache-2.0 |
| `renderdoc-sys` | 1.1.0 | MIT OR Apache-2.0 |
| `ring` | 0.17.14 | Apache-2.0 AND ISC |
| `ropey` | 1.6.1 | MIT |
| `rquickjs-core` | 0.14.0 | MIT |
| `rquickjs-macro` | 0.14.0 | MIT |
| `rquickjs-sys` | 0.14.0 | MIT |
| `rquickjs` | 0.14.0 | MIT |
| `rust_h264` | 0.6.1 | MIT OR Apache-2.0 |
| `rustc_version` | 0.4.1 | MIT OR Apache-2.0 |
| `rustc-hash` | 1.1.0 | Apache-2.0/MIT |
| `rustc-hash` | 2.1.3 | Apache-2.0 OR MIT |
| `rustel-hydra` | 0.2.3 | AGPL-3.0-or-later |
| `rustel-studio-themes` | 0.2.0 | AGPL-3.0-or-later |
| `rustel-talkit` | 0.1.2 | AGPL-3.0-or-later |
| `rustfft` | 6.4.1 | MIT OR Apache-2.0 |
| `rustix` | 0.38.44 | Apache-2.0 WITH LLVM-exception OR Apache-2.0 OR MIT |
| `rustix` | 1.1.4 | Apache-2.0 WITH LLVM-exception OR Apache-2.0 OR MIT |
| `rustls-pki-types` | 1.15.1 | MIT OR Apache-2.0 |
| `rustls-webpki` | 0.103.14 | ISC |
| `rustls` | 0.23.46 | Apache-2.0 OR ISC OR MIT |
| `rustversion` | 1.0.23 | MIT OR Apache-2.0 |
| `rusty-xinput` | 1.3.0 | Zlib OR Apache-2.0 OR MIT |
| `rusty_h265-accel` | 0.6.2 | Apache-2.0 |
| `rusty_h265` | 0.6.2 | Apache-2.0 |
| `ryu` | 1.0.23 | Apache-2.0 OR BSL-1.0 |
| `same-file` | 1.0.6 | Unlicense/MIT |
| `scoped-tls` | 1.0.1 | MIT/Apache-2.0 |
| `scopeguard` | 1.2.0 | MIT OR Apache-2.0 |
| `sctk-adwaita` | 0.10.1 | MIT |
| `self_cell` | 1.3.0 | Apache-2.0 OR GPL-2.0-only |
| `semver` | 1.0.28 | MIT OR Apache-2.0 |
| `seq-macro` | 0.3.6 | MIT OR Apache-2.0 |
| `serde_core` | 1.0.229 | MIT OR Apache-2.0 |
| `serde_derive` | 1.0.229 | MIT OR Apache-2.0 |
| `serde_json` | 1.0.151 | MIT OR Apache-2.0 |
| `serde` | 1.0.229 | MIT OR Apache-2.0 |
| `serial-core` | 0.4.0 | MIT |
| `serial-unix` | 0.4.0 | MIT |
| `serial-windows` | 0.4.0 | MIT |
| `serial` | 0.4.0 | MIT |
| `serialport` | 4.9.0 | MPL-2.0 |
| `sha1` | 0.11.0 | MIT OR Apache-2.0 |
| `sha2` | 0.10.9 | MIT OR Apache-2.0 |
| `sha2` | 0.11.0 | MIT OR Apache-2.0 |
| `shared_library` | 0.1.9 | Apache-2.0/MIT |
| `shell-words` | 1.1.1 | MIT/Apache-2.0 |
| `shlex` | 2.0.1 | MIT OR Apache-2.0 |
| `signal-hook-mio` | 0.3.0 | MIT OR Apache-2.0 |
| `signal-hook-registry` | 1.4.8 | MIT OR Apache-2.0 |
| `signal-hook` | 0.3.18 | Apache-2.0/MIT |
| `signal-hook` | 0.4.6 | MIT OR Apache-2.0 |
| `signalsmith-stretch` | 0.1.0 | MIT |
| `simd_cesu8` | 1.2.0 | Apache-2.0 OR MIT |
| `simd-adler32` | 0.3.10 | MIT |
| `simdutf8` | 0.1.5 | MIT OR Apache-2.0 |
| `similar` | 2.7.0 | Apache-2.0 |
| `siphasher` | 1.0.3 | MIT/Apache-2.0 |
| `slab` | 0.4.12 | MIT |
| `slotmap` | 1.1.1 | Zlib |
| `smallstr` | 0.3.1 | MIT OR Apache-2.0 |
| `smallvec` | 1.16.6 | MIT OR Apache-2.0 |
| `smawk` | 0.3.3 | MIT |
| `smithay-client-toolkit` | 0.19.2 | MIT |
| `smol_str` | 0.2.2 | MIT OR Apache-2.0 |
| `socket2` | 0.6.5 | MIT OR Apache-2.0 |
| `softbuffer` | 0.4.8 | MIT OR Apache-2.0 |
| `spirv` | 0.3.0+sdk-1.3.268.0 | Apache-2.0 |
| `stable_deref_trait` | 1.2.1 | MIT OR Apache-2.0 |
| `static_assertions` | 1.1.0 | MIT OR Apache-2.0 |
| `str_indices` | 0.4.4 | MIT OR Apache-2.0 |
| `strength_reduce` | 0.2.4 | MIT OR Apache-2.0 |
| `strict-num` | 0.1.1 | MIT |
| `strsim` | 0.11.1 | MIT |
| `strum_macros` | 0.26.4 | MIT |
| `strum_macros` | 0.28.0 | MIT |
| `strum` | 0.26.3 | MIT |
| `strum` | 0.28.0 | MIT |
| `subtle` | 2.6.1 | BSD-3-Clause |
| `symphonia-bundle-mp3` | 0.5.5 | MPL-2.0 |
| `symphonia-codec-aac` | 0.5.5 | MPL-2.0 |
| `symphonia-codec-vorbis` | 0.5.5 | MPL-2.0 |
| `symphonia-core` | 0.5.5 | MPL-2.0 |
| `symphonia-format-isomp4` | 0.5.5 | MPL-2.0 |
| `symphonia-format-mkv` | 0.5.5 | MPL-2.0 |
| `symphonia-format-ogg` | 0.5.5 | MPL-2.0 |
| `symphonia-metadata` | 0.5.5 | MPL-2.0 |
| `symphonia-utils-xiph` | 0.5.5 | MPL-2.0 |
| `symphonia` | 0.5.5 | MPL-2.0 |
| `syn` | 1.0.109 | MIT OR Apache-2.0 |
| `syn` | 2.0.119 | MIT OR Apache-2.0 |
| `syn` | 3.0.3 | MIT OR Apache-2.0 |
| `synstructure` | 0.13.2 | MIT |
| `tachyonfx` | 0.25.1 | MIT |
| `tempfile` | 3.27.0 | MIT OR Apache-2.0 |
| `termcolor` | 1.4.1 | Unlicense OR MIT |
| `termina` | 0.3.3 | MIT OR MPL-2.0 |
| `terminal_size` | 0.4.4 | MIT OR Apache-2.0 |
| `terminfo` | 0.9.0 | WTFPL |
| `termios` | 0.2.2 | MIT |
| `termios` | 0.3.3 | MIT |
| `termwiz` | 0.23.3 | MIT |
| `textwrap` | 0.16.2 | MIT |
| `thiserror-impl` | 1.0.69 | MIT OR Apache-2.0 |
| `thiserror-impl` | 2.0.20 | MIT OR Apache-2.0 |
| `thiserror` | 1.0.69 | MIT OR Apache-2.0 |
| `thiserror` | 2.0.20 | MIT OR Apache-2.0 |
| `time-core` | 0.1.9 | MIT OR Apache-2.0 |
| `time` | 0.3.55 | MIT OR Apache-2.0 |
| `tiny-skia-path` | 0.11.4 | BSD-3-Clause |
| `tiny-skia` | 0.11.4 | BSD-3-Clause |
| `tiny-xlib` | 0.2.5 | MIT OR Apache-2.0 OR Zlib |
| `tinystr` | 0.8.4 | Unicode-3.0 |
| `to_method` | 1.1.0 | CC0-1.0 |
| `tokio-macros` | 2.7.2 | MIT |
| `tokio` | 1.53.1 | MIT |
| `toml_datetime` | 1.1.1+spec-1.1.0 | MIT OR Apache-2.0 |
| `toml_edit` | 0.25.13+spec-1.1.0 | MIT OR Apache-2.0 |
| `toml_parser` | 1.1.3+spec-1.1.0 | MIT OR Apache-2.0 |
| `tracing-attributes` | 0.1.31 | MIT |
| `tracing-core` | 0.1.36 | MIT |
| `tracing` | 0.1.44 | MIT |
| `transpose` | 0.2.3 | MIT OR Apache-2.0 |
| `ttf-parser` | 0.25.1 | MIT OR Apache-2.0 |
| `tungstenite` | 0.30.0 | MIT OR Apache-2.0 |
| `typenum` | 1.20.1 | MIT OR Apache-2.0 |
| `ucd-trie` | 0.1.7 | MIT OR Apache-2.0 |
| `unescaper` | 0.1.10 | MIT OR GPL-3.0-only |
| `unicode-id-start` | 1.4.0 | (MIT OR Apache-2.0) AND Unicode-3.0 |
| `unicode-ident` | 1.0.24 | (MIT OR Apache-2.0) AND Unicode-3.0 |
| `unicode-linebreak` | 0.1.5 | Apache-2.0 |
| `unicode-segmentation` | 1.13.3 | MIT OR Apache-2.0 |
| `unicode-truncate` | 2.0.1 | MIT OR Apache-2.0 |
| `unicode-width` | 0.2.2 | MIT OR Apache-2.0 |
| `unicode-xid` | 0.2.6 | MIT OR Apache-2.0 |
| `untrusted` | 0.9.0 | ISC |
| `ureq` | 2.12.1 | MIT OR Apache-2.0 |
| `url` | 2.5.8 | MIT OR Apache-2.0 |
| `utf8_iter` | 1.0.4 | Apache-2.0 OR MIT |
| `utf8parse` | 0.2.2 | Apache-2.0 OR MIT |
| `uuid` | 1.25.0 | Apache-2.0 OR MIT |
| `vec_map` | 0.8.2 | MIT/Apache-2.0 |
| `version_check` | 0.9.5 | MIT/Apache-2.0 |
| `vsimd` | 0.8.0 | MIT |
| `vst3` | 0.3.0 | MIT OR Apache-2.0 |
| `vtparse` | 0.6.2 | MIT |
| `walkdir` | 2.5.0 | Unlicense/MIT |
| `wasi` | 0.11.1+wasi-snapshot-preview1 | Apache-2.0 WITH LLVM-exception OR Apache-2.0 OR MIT |
| `wasip2` | 1.0.4+wasi-0.2.12 | Apache-2.0 WITH LLVM-exception OR Apache-2.0 OR MIT |
| `wasm-bindgen-backend` | 0.2.100 | MIT OR Apache-2.0 |
| `wasm-bindgen-futures` | 0.4.50 | MIT OR Apache-2.0 |
| `wasm-bindgen-macro-support` | 0.2.100 | MIT OR Apache-2.0 |
| `wasm-bindgen-macro` | 0.2.100 | MIT OR Apache-2.0 |
| `wasm-bindgen-shared` | 0.2.100 | MIT OR Apache-2.0 |
| `wasm-bindgen` | 0.2.100 | MIT OR Apache-2.0 |
| `wayland-backend` | 0.3.17 | MIT |
| `wayland-client` | 0.31.15 | MIT |
| `wayland-csd-frame` | 0.3.0 | MIT |
| `wayland-cursor` | 0.31.14 | MIT |
| `wayland-protocols-plasma` | 0.3.12 | MIT |
| `wayland-protocols-wlr` | 0.3.12 | MIT |
| `wayland-protocols` | 0.32.13 | MIT |
| `wayland-scanner` | 0.31.11 | MIT |
| `wayland-sys` | 0.31.11 | MIT |
| `web-sys` | 0.3.77 | MIT OR Apache-2.0 |
| `web-time` | 1.1.0 | MIT OR Apache-2.0 |
| `webpki-roots` | 0.26.11 | CDLA-Permissive-2.0 |
| `webpki-roots` | 1.0.9 | CDLA-Permissive-2.0 |
| `weezl` | 0.1.12 | MIT OR Apache-2.0 |
| `wezterm-bidi` | 0.2.3 | MIT AND Unicode-DFS-2016 |
| `wezterm-blob-leases` | 0.1.1 | MIT |
| `wezterm-color-types` | 0.3.0 | MIT |
| `wezterm-dynamic-derive` | 0.1.1 | MIT |
| `wezterm-dynamic` | 0.2.1 | MIT |
| `wezterm-input-types` | 0.1.0 | MIT |
| `wgpu-core-deps-apple` | 26.0.0 | MIT OR Apache-2.0 |
| `wgpu-core-deps-emscripten` | 26.0.0 | MIT OR Apache-2.0 |
| `wgpu-core-deps-windows-linux-android` | 26.0.0 | MIT OR Apache-2.0 |
| `wgpu-core` | 26.0.1 | MIT OR Apache-2.0 |
| `wgpu-hal` | 26.0.6 | MIT OR Apache-2.0 |
| `wgpu-types` | 26.0.0 | MIT OR Apache-2.0 |
| `wgpu` | 26.0.1 | MIT OR Apache-2.0 |
| `winapi-i686-pc-windows-gnu` | 0.4.0 | MIT/Apache-2.0 |
| `winapi-util` | 0.1.11 | Unlicense OR MIT |
| `winapi-x86_64-pc-windows-gnu` | 0.4.0 | MIT/Apache-2.0 |
| `winapi` | 0.3.9 | MIT/Apache-2.0 |
| `windows_aarch64_gnullvm` | 0.42.2 | MIT OR Apache-2.0 |
| `windows_aarch64_gnullvm` | 0.52.6 | MIT OR Apache-2.0 |
| `windows_aarch64_gnullvm` | 0.53.1 | MIT OR Apache-2.0 |
| `windows_aarch64_msvc` | 0.42.2 | MIT OR Apache-2.0 |
| `windows_aarch64_msvc` | 0.52.6 | MIT OR Apache-2.0 |
| `windows_aarch64_msvc` | 0.53.1 | MIT OR Apache-2.0 |
| `windows_i686_gnu` | 0.42.2 | MIT OR Apache-2.0 |
| `windows_i686_gnu` | 0.52.6 | MIT OR Apache-2.0 |
| `windows_i686_gnu` | 0.53.1 | MIT OR Apache-2.0 |
| `windows_i686_gnullvm` | 0.52.6 | MIT OR Apache-2.0 |
| `windows_i686_gnullvm` | 0.53.1 | MIT OR Apache-2.0 |
| `windows_i686_msvc` | 0.42.2 | MIT OR Apache-2.0 |
| `windows_i686_msvc` | 0.52.6 | MIT OR Apache-2.0 |
| `windows_i686_msvc` | 0.53.1 | MIT OR Apache-2.0 |
| `windows_x86_64_gnu` | 0.42.2 | MIT OR Apache-2.0 |
| `windows_x86_64_gnu` | 0.52.6 | MIT OR Apache-2.0 |
| `windows_x86_64_gnu` | 0.53.1 | MIT OR Apache-2.0 |
| `windows_x86_64_gnullvm` | 0.42.2 | MIT OR Apache-2.0 |
| `windows_x86_64_gnullvm` | 0.52.6 | MIT OR Apache-2.0 |
| `windows_x86_64_gnullvm` | 0.53.1 | MIT OR Apache-2.0 |
| `windows_x86_64_msvc` | 0.42.2 | MIT OR Apache-2.0 |
| `windows_x86_64_msvc` | 0.52.6 | MIT OR Apache-2.0 |
| `windows_x86_64_msvc` | 0.53.1 | MIT OR Apache-2.0 |
| `windows-collections` | 0.3.2 | MIT OR Apache-2.0 |
| `windows-core` | 0.58.0 | MIT OR Apache-2.0 |
| `windows-core` | 0.62.2 | MIT OR Apache-2.0 |
| `windows-future` | 0.3.2 | MIT OR Apache-2.0 |
| `windows-implement` | 0.58.0 | MIT OR Apache-2.0 |
| `windows-implement` | 0.60.2 | MIT OR Apache-2.0 |
| `windows-interface` | 0.58.0 | MIT OR Apache-2.0 |
| `windows-interface` | 0.59.3 | MIT OR Apache-2.0 |
| `windows-link` | 0.2.1 | MIT OR Apache-2.0 |
| `windows-numerics` | 0.3.1 | MIT OR Apache-2.0 |
| `windows-result` | 0.2.0 | MIT OR Apache-2.0 |
| `windows-result` | 0.4.1 | MIT OR Apache-2.0 |
| `windows-strings` | 0.1.0 | MIT OR Apache-2.0 |
| `windows-strings` | 0.5.1 | MIT OR Apache-2.0 |
| `windows-sys` | 0.45.0 | MIT OR Apache-2.0 |
| `windows-sys` | 0.52.0 | MIT OR Apache-2.0 |
| `windows-sys` | 0.60.2 | MIT OR Apache-2.0 |
| `windows-sys` | 0.61.2 | MIT OR Apache-2.0 |
| `windows-targets` | 0.42.2 | MIT OR Apache-2.0 |
| `windows-targets` | 0.52.6 | MIT OR Apache-2.0 |
| `windows-targets` | 0.53.5 | MIT OR Apache-2.0 |
| `windows-threading` | 0.2.1 | MIT OR Apache-2.0 |
| `windows` | 0.58.0 | MIT OR Apache-2.0 |
| `windows` | 0.62.2 | MIT OR Apache-2.0 |
| `winit` | 0.30.13 | Apache-2.0 |
| `winnow` | 1.0.4 | MIT |
| `winreg` | 0.10.1 | MIT |
| `wit-bindgen` | 0.57.1 | Apache-2.0 WITH LLVM-exception OR Apache-2.0 OR MIT |
| `writeable` | 0.6.4 | Unicode-3.0 |
| `x11-dl` | 2.21.0 | MIT |
| `x11rb-protocol` | 0.13.2 | MIT OR Apache-2.0 |
| `x11rb` | 0.13.2 | MIT OR Apache-2.0 |
| `xcursor` | 0.3.11 | MIT |
| `xkbcommon-dl` | 0.4.2 | MIT |
| `xkeysym` | 0.2.1 | MIT OR Apache-2.0 OR Zlib |
| `xml-rs` | 0.8.29 | MIT |
| `yoke-derive` | 0.8.2 | Unicode-3.0 |
| `yoke` | 0.8.3 | Unicode-3.0 |
| `yrs` | 0.28.2 | MIT |
| `zerocopy-derive` | 0.7.35 | BSD-2-Clause OR Apache-2.0 OR MIT |
| `zerocopy-derive` | 0.8.56 | BSD-2-Clause OR Apache-2.0 OR MIT |
| `zerocopy` | 0.7.35 | BSD-2-Clause OR Apache-2.0 OR MIT |
| `zerocopy` | 0.8.56 | BSD-2-Clause OR Apache-2.0 OR MIT |
| `zerofrom-derive` | 0.1.7 | Unicode-3.0 |
| `zerofrom` | 0.1.8 | Unicode-3.0 |
| `zeroize` | 1.9.0 | Apache-2.0 OR MIT |
| `zerotrie` | 0.2.5 | Unicode-3.0 |
| `zerovec-derive` | 0.11.4 | Unicode-3.0 |
| `zerovec` | 0.11.7 | Unicode-3.0 |
| `zmij` | 1.0.23 | MIT |
| `zune-core` | 0.5.3 | MIT OR Apache-2.0 OR Zlib |
| `zune-jpeg` | 0.5.15 | MIT OR Apache-2.0 OR Zlib |

## Strudel documentation text

The built-in reference includes descriptions, parameter notes and examples
adapted from the Strudel packages' JSDoc comments
(AGPL-3.0-or-later, https://strudel.cc), alongside documentation written for
Rustel. The adapted text lives in `crates/core/src/control_catalog.rs`,
`crates/core/src/register/`, `crates/jsruntime/src/install/surface.rs` and
`crates/jsruntime/src/install/compat/patterns.rs`.
`UPSTREAM_DOC_REVISION` in `crates/studio/src/reference.rs` records
its source revision. The text is redistributed under the same licence as
the rest of this project.

The two scores in `crates/runtime/tests/e2e/scores/docs/kabelsalat/` come from
Aria (@glossing)'s examples in `packages/core/pattern.mjs` at Strudel revision
`a3302cf16746d2f6f7c706be47f1ca85db497aa5`. Their headers preserve the
Strudel contributors' copyright and AGPL-3.0-or-later notice.
