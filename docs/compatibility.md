# Compatibility limits

This page lists native support limits and missing or inactive features
compared with strudel.cc.
Studio's reference describes each call and its limits.

## Native support with limits

| Feature | Limit |
| --- | --- |
| KabelSalat graphs | Graphs run natively with `K`, `worklet`, `S` and `audioin`. Custom JS ugens (`registerUgen`) and inline widgets are not supported, and graphs have bounded resource limits. See [KabelSalat graphs](kabelsalat.md) for details. |
| Csound | Native instruments are supported. Requires double-precision Csound 6.18 or later 6.x. One-shot commands require `--allow-csound`. Studio enables native orchestras at startup. Audio uses the host sample rate, stereo output and `ksmps=1`. See [Csound](csound.md) for loading, instruments and routing. |
| `mousex`, `mouseX`, `mousey`, `mouseY` | Follow the mouse over the terminal in Studio, from 0 to 1. Elsewhere and in exports they return 0. |

## Unsupported features

| Feature | Limit |
| --- | --- |
| `getDuration`, `getDur` | Sample-duration lookup is not implemented. These calls report an error. |
| Browser DOM | There is no `document`. Raw DOM calls fail. `slider()` and `sliderWithID()` work natively in Studio without a browser DOM. |
| Dynamic `import()` | `await import('https://...')` runs a script from a trusted origin as setup code and gives an empty module instead of ES module exports. Relative `import()` is refused. See [Script imports](studio.md#script-imports). |

## Accepted without native support

These names remain available, but the named feature is inactive.

| Names | Native behavior |
| --- | --- |
| `aliasBank` | Does not register bank aliases of your own. The default aliases are applied anyway. |
| `loadSoundfont` | Returns an empty object without loading a custom `.sf2` file. Built-in `gm_*` soundfonts work natively. |
| `.speak()`, `.soundfont()`, `.dough()`, `.fscope()` | Return the pattern unchanged. They do not produce speech, play a custom soundfont, switch to the dough synth engine, or open a frequency scope. Use `talkit()` for native speech synthesis. |
| `.onSchedule()`, `.onTrigger()`, `.onTriggerTime()` | Return the pattern without calling the callback. |
| `addEventListener`, `removeEventListener` | Accept the call. Rustel has no browser events, and the listener is never called. |
| `theme`, `fontFamily`, `fontSize` | Do not change Studio's appearance. |
| Hydra browser features | Screen, stream and canvas sources, custom GLSL functions, `setResolution()` and render-loop hooks do nothing. Shared sketches that use them still run. See [Visuals](hydra.md#what-a-score-cannot-do-here). |
| `keyDown`, `whenKey` | Do not read keyboard input. `keyDown` replaces each value with `false`. `whenKey` returns the pattern unchanged. |
| `mondo`, `tidal`, `.mqtt()`, phone motion and orientation sensors, and other strudel.cc stand-ins | Accepted so shared scores still run, with a one-time `[warn] <name> is not supported in rustel` log. Stand-in globals and motion signals (`accX`, `oriA`, `gravX`, `rotX` and similar) return `silence`. Stand-in methods such as `.mqtt()` return the pattern unchanged. |
