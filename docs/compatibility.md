# Compatibility limits

This page lists native support limits and missing or inactive features
compared with strudel.cc.
Studio's reference describes each call and its limits.

## Native support with limits

| Feature | Limit |
| --- | --- |
| KabelSalat graphs | Play a `.kabel` score or use the `kabelsalat` tag in Strudel. The same native engine runs `K` and `worklet` graphs. Custom JS ugens (`registerUgen`) and inline widgets are not supported, and graphs have bounded resource limits. See [KabelSalat graphs](kabelsalat.md) for details. |
| Csound | Native instruments are supported. Requires double-precision Csound 6.18 or later 6.x. One-shot commands require `--allow-csound`. Studio enables native orchestras at startup. Audio uses the host sample rate, stereo output and `ksmps=1`. See [Csound](csound.md) for loading, instruments and routing. |
| `mousex`, `mouseX`, `mousey`, `mouseY` | Follow the mouse over the terminal in Studio, from 0 to 1. Elsewhere and in exports they return 0. |
| `keyDown`, `_keyDown`, `whenKey` | Follow held terminal keys in Studio when playback is running (terminals without key-release reporting use a short hold window). Elsewhere and in exports they return `false`. |
| Dynamic `import()` | `await import('https://...')` runs classic scripts as setup code and evaluates ES modules to return their named and default exports. Relative `./...` imports require an explicit local root grant and stay confined to that directory. See [Script imports](studio.md#script-imports). |
| `loadSoundfont`, `.soundfont()` | Parse and play custom SoundFont 2 (`.sf2`) files natively using the same source access policy as `samples()`, in addition to built-in `gm_*` banks. |
| `.onSchedule()`, `.onTrigger()`, `.onTriggerTime()` | Run JavaScript callbacks on the host thread under a strict per-hook time budget with side effects disabled. Pass `true` as the second argument to `.onSchedule()` / `.onTrigger()` to suppress local audio. |
| `.mqtt()`, `.robot()`, `motor`, `move`, `topic` | Publish MQTT 3.1.1 QoS 0 messages over `mqtt://`, `tcp://`, and `ws://`. Loopback brokers are permitted by default; other IP literals require `--allow-mqtt-host <IP>`. Hostnames other than `localhost` and TLS schemes are refused. |
| `.superdirt()`, `.sdbus()` | Send SuperDirt `/dirt/play` onsets and mid-note `/c_set` control bus updates over UDP OSC. Loopback hosts are permitted by default. Other IP literals require `--allow-osc-host <IP>`. |
| `timeStretch` | A Rustel-only control that changes sample duration and keeps pitch. Use a positive ratio up to `16`. Values below `0.0625` use `0.0625`. The output rounds to the nearest frame and keeps at least one frame. |
| `lfo()`, `env()`, `bmod()` | Cannot move `stretch`. Rustel skips that modulator with a warning. |
| `websocket(url)` | Reads live JSON messages over `ws://` through a host-mediated RFC 6455 client. All connections are off by default and require `--allow-websocket <URL>` or a grant in Studio Settings. Offline bounces never open sockets. |
| `tidal`, `initTidal` | Native bounded Haskell/Tidal frontend supporting `d1`..`d16` and `p "name"` lanes, `do` blocks, `let` and `where` bindings, `if`/`then`/`else`, tuples, list cons and concat (`:`, `++`), negative arguments, backtick infix application, curried application, lambdas, operator sections, lists, mini-notation source offsets, plugin calls with their parameters (`vst "ott" "depth" 0.6`), type annotations and signatures such as `:: Pattern Double`, which are read and skipped, and Tidal combination operators (`$`, `&`, `.`, `#`, `>`, `+`, `-`, `*`, `/`, `|+`, `+|`, `|+|`, `||+` and the same for `-`, `*`, `/`, `%`, `**`, `<`, `>`, `~>`, `<~`, `<$>`, and `%` for ratios such as `1%8`). A string is mini-notation, except where the function takes a text, such as `bbexpr` or `csound`. A tuple of numbers gives as many arguments, as in `zoom (0.25, 0.75)`. A function on the right of `#`, such as `csound "triangle"`, `midi 0` or `fast 2`, gets the pattern. General Haskell features such as type classes and pattern matching are not supported. A `.tidal` file is one Tidal program with no wrapper. In Studio, Scene ▸ Language ▸ Tidal renames a scene to `.tidal`. |
| `mondo`, `mondolang`, `mondi` | Native bounded Mondo frontend supporting `[]`, `<>`, `{}` sequences, `,`/`$` stacks, `|` choices, infix operators (`*`, `/`, `:`, `!`, `@`, `%`, `?`, `+`, `-`, `..`, `&`), `#` pipes (a name that is only a pattern method, such as `sc`, is called on the piped pattern), leading `#` lambdas, Lisp forms (`fn`, `let`, `def`, `match`, `if`), patterned function application, and live source offsets. An argument is a pattern, except where the function takes a value, such as the port of `# midi 0` or the URL of `samples`. As upstream, a `$` lane cannot be muted or soloed: `_$:` and `S$:` are Strudel labels, not Mondo syntax. A `.mondo` file is one Mondo program with no wrapper; in Studio, Scene ▸ Language ▸ Mondo renames a scene to `.mondo`. |

## Tidal chords and scales

In a `.tidal` score, `n` reads pitches in semitones from middle C.
`c5` is 0 and `c4` is -12. Write `'maj` for C major or put the root
before the apostrophe. A second apostrophe sets the voice count.
`c'maj'4` gives 0, 4, 7 and 12. The limit is 128 voices per chord.
Use `'i` for an inversion, `'o` for an open voicing or `'d2` for drop 2.

```tidal
d1 $ arpeggiate $ n "c'maj'4 e'min7" # s "superpiano"
d2 $ n (scale "minor" "0 2 4 6") # s "supermandolin"
```

`arpeggiate` plays the notes in order within each chord's step.
Use `arp "<updown thumbup>"` to change the order each cycle.
`qtrigger` aligns the start of a pattern to the next cycle when you edit it.
`seqP` plays each section once at its specified cycles.

Run `chordList`, `chordTable` or `scaleList` on a line of its own to print
the names or intervals in the log. The imports `Sound.Tidal.Chords` and
`Sound.Tidal.Scales` are optional. Use `drawLine "a b ~ c"` to see the rhythm.

Rustel uses local FM sounds for `supermandolin` and `superpiano` when no
sample or SynthDef has that name. On these presets, `octave 5` keeps
the pitch and `octave 4` lowers it by an octave.
To play chords through SuperDirt, use `n` and add
`# superdirt 57120 57110` with SuperDirt running. Rustel sends `note`
as an absolute MIDI pitch over OSC.

Some course examples need changes. Use `legato` for a multiple of the
step duration. The local `sustain` control sets the envelope level.
On the local `supersaw`, use `note` for pitch. Its `n` control sets detune.
Rustel does not support `resetCycles`, `stripe`, `ur` or patterns inside
chord modifiers. To alternate voice counts, write `n "<c'maj'4 c'maj'6>"`.

## Unsupported features

| Feature | Limit |
| --- | --- |
| Browser DOM | There is no `document`. Raw DOM calls fail. `slider()` and `sliderWithID()` work natively in Studio without a browser DOM. |

## Accepted without native support

These names remain available, but the named feature is inactive.

| Names | Native behavior |
| --- | --- |
| `dough` | Returns the pattern unchanged, as `.dough()` and as `dough(pattern)`. It does not switch to the dough synth engine. |
| `addEventListener`, `removeEventListener` | Accept the call. Rustel has no browser events, and the listener is never called. |
| `fontFamily`, `fontSize` | Do not change Studio's appearance. |
| Hydra browser features | Screen, stream and canvas sources and custom GLSL functions do nothing. `setResolution()` and `update` / `afterUpdate` render-loop hooks run natively. See [Visuals](hydra.md#what-a-score-cannot-do-here). |
| Phone motion and orientation sensors and other browser-only globals | Accepted so shared scores still run, with a one-time `[warn] <name> is not supported in rustel` log. Stand-in globals and motion signals (`accX`, `oriA`, `gravX`, `rotX` and similar) return `silence`. |
