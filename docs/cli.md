# Command line

Use `rustel --help` or `rustel <command> --help` for all options.
Use `rustel studio` for the [terminal editor](studio.md).

## Play

```sh
rustel play song.strudel
rustel play song.strudel --watch
```

A `.kabel` file is read as KabelSalat, a `.mondo` file is read as Mondo, a `.tidal` file as Tidal, a `.scd` file as
SuperCollider and a `.mini` file as mini-notation. Any other score is Strudel.

Press Ctrl+C to stop. With `--watch`, each saved change updates playback.
If evaluation or the first scheduling window fails, the last valid score
continues.

A score of patterns, controls, functions, arrows and lanes is native: rustel
builds it with no script engine. A form that only JavaScript has, such as a
loop or an index, moves the score to the script engine, which costs more
time and memory. The start line and each update line then say so, with the
line of the score that needs the engine:

```text
Updated song.strudel · script engine, line 12 needs it
```

With `--json`, the `live` start event and each `reload` event hold `engine`
(`native` or `script`) and `script_line`.

Add `--prebake setup.js` to load helpers before the score. Put shared functions
on `globalThis`. A prebake cannot set tempo, select MIDI input, or open visuals.
Studio has its own prebakes in Settings.

A score loads a helper script with
`await import('https://glossing.dev/scripts.js')`. Name each origin you trust:

```sh
rustel play song.strudel --allow-import-origin https://glossing.dev
```

Rustel fetches the script and runs the script as setup code before the score.
With no flag, the score stops and names the origin. `export`, `check` and the
other score commands accept the flag too. See
[Script imports](../SECURITY.md#script-imports).

A score loads a script on this machine with `await import('./helpers.mjs')`.
Name the folder that holds the scripts:

```sh
rustel play song.strudel --allow-local-scripts ~/songs/lib
```

The path is relative to that folder and cannot leave it.

Use `--buffer-frames 128` to request an audio buffer of 32-16384 frames.
Increase it if sound crackles. Studio calls this setting `audio out latency`.
The device can use a different size. See [Hardware](hardware.md).

Use `--link` to join the Link session on the local network, sharing tempo
and the play and stop states with the other participants. Joining starts no
playback by itself: a session that plays starts this one too. The flag is
not kept between runs. Studio has the same switch on the `link` tab of its
Devices panel.

## Export

```sh
rustel export song.strudel -o take.wav --duration 30s
rustel export song.strudel -o take.mp3 --cycles 32
rustel export song.strudel -o take.wav --duration 30s \
  --until-silence --silence-floor -60 --silence-hold 2
rustel export song.strudel --format midi -o take.mid
```

The `--until-silence` command renders the length you give, 30 seconds in the
example above and 8 cycles when no length is given, then waits for audio to
stay below **−60 dBFS for 2 seconds**. The file ends where that silence began. Silence detection starts only after audio
has reached the threshold. The extra time is limited to 60 seconds, including
for a score that never reaches the threshold. These are the default floor
and hold values.

`export` and `render` are the same command. Export uses no audio device.
The defaults are 8 cycles and a 16-bit stereo WAV at 48 kHz, saved beside the
score. `--duration` accepts `30s`, `2m`, `1:30`, `1h`, or `16b`. Durations of
at least one cycle round to the nearest whole cycle. `--prebake setup.js`
loads helpers before the score, as for `play`.

| Format | Output |
| --- | --- |
| `scalar-wav` | 16-bit WAV; default |
| `scalar-f32` | Unclamped float WAV |
| `mp3` | 320 kbps MP3 |
| `onset-json` | Scheduled events |
| `wav` | Silent timing file |
| `midi` | Type 1 MIDI file |

The output extension selects MP3, JSON, or MIDI. Use `--format` to choose explicitly.
Ctrl+C stops a WAV or MP3 export. A WAV export keeps a partial file once
writing has started.

If several lanes set `cps` at the same time, WAV and MP3 exports use the
highest value. Playback uses the last value in score order. Set the tempo
in one lane to keep both in sync.

`--stems` writes a `<name> stems` folder beside the file: the same bounce as
`main.wav`, plus one stereo WAV per sounding orbit, named by its orbit number
(`1.wav` for the default orbit, `0.wav` for `o(0)`), in the export format.
The stems are tapped after each orbit's delay, reverb, filter, duck and fader,
before the master, so they sum back to an unmastered main and mastering stays
in the DAW. Stems need a WAV format and refuse to overwrite an existing
folder.

Use `--multichannel` to write one WAV with up to 32 outputs before the master
limiter. Orbits 0 and 1 share outputs 1 and 2. Orbit 2 uses outputs 3 and 4.
Each extra orbit adds a pair. The first note in an orbit can select outputs
with `channels`. For example, `channels("1:2:5:6")` sends the same stereo pair
to outputs 1 and 2 and outputs 5 and 6. Unused outputs stay silent.
Choose either `--stems` or `--multichannel`.

```sh
rustel export -e 'stack(s("goabd*4"), note("c3 e3").orbit(2))' --cycles 2 --multichannel -o parts.wav
```

A MIDI export writes a Type 1 MIDI file. `--ppq` sets the ticks per quarter note
(default 480). `--meter N/D` sets the meter (default 4/4). MIDI carries notes,
controllers, programs, pitch bend, and channel aftertouch. It has no audio, so
`--until-silence` is refused. Haps with no note and no drum or General MIDI
sound are skipped and counted.

## Import MIDI

```sh
rustel import-midi song.mid
rustel import-midi song.mid -o song.strudel --force
```

`import-midi` reads a format 0 or 1 Standard MIDI File and writes a Rustel
score. The default output is the input name with `.strudel`. It refuses to
replace the input or an existing score without `--force`. `--json` prints one
JSON report.

The import keeps the first tempo and first meter. Later changes are reported.
Notes pair first in, first out for each channel and key. Channel 10 becomes
drums. The importer picks a grid from 4 to 64 steps per bar and reports when it
must quantize. A file longer than one bar appends `.slow(bars)` to each lane.
Note velocity, controllers, pitch bend, aftertouch, ports, and sysex are not
imported. The report lists warnings. Limits are 16 MiB, 1,000,000 events, 4096
bars, and 4 MiB of generated score.

CLI export has no master limiter. Its voice limit is 128 unless the score
calls `setMaxPolyphony`. Score-level `.limit()` still applies.
[Studio export](studio.md#export) can use the live set's limiter and voice limit.

## Check and query

```sh
rustel check song.strudel
rustel check song.strudel --outline
rustel query -e 'note("c e g").s("piano")' --begin 0 --end 2 --json
rustel doc euclid
rustel doc --all --json
rustel lsp --stdio
rustel validate song.strudel
rustel bench song.strudel
```

`check` checks syntax, mini-notation, names, and arguments without playback.
It loads each plugin a lane names, as an export does, and reports a plugin,
preset or parameter name that the export skips. It also reports a note of the
first cycle that an export refuses, a missing file of a local sample map, and
a Hydra sketch that Studio refuses. A line that starts with `note` is a
remark, such as a value that plays as something else, and does not fail the
check. The last line says whether the score runs natively or needs the script
engine, with the line that needs it.
Pass `--outline` to print the statement and call tree with each node marked
`native` or `script`. The marks read the text alone. The last line also knows
the values, such as a name in a sum that holds a text. With `--json`, the final
`check` object carries `status`, `engine`, `script_line`, and `outline` when
`--outline` is set.
`query` prints pattern events; JSON uses exact fractions. Query errors and
refused sample imports return a failure status. A score must end on a pattern
or collect patterns with `$:`. A definition-only `register(...)` is valid setup.
`--prebake setup.js` runs a setup before the score in both, as for `play`, so
a helper it defines is not reported as an unknown function.

`doc --all` lists every reference entry and `doc --all --json` exports the full
catalogue for editor tooling. `lsp --stdio` runs the built-in language server
for completion, hover, and live diagnostics without starting audio. The
[rustel-vscode](https://github.com/tzfm/rustel-vscode) extension uses it. See
[Integrations](integrations.md) for LSP setup and live `--ui-events` telemetry
and control commands.

`validate`, `bench`, and `trace` provide validation, timing, and scheduling
reports. Use their `--help` for options. `trace` gives no sound without
`--device-audio`. Use `rustel play song.strudel` to hear a score. Hydra
pictures are visible in Studio; CLI playback and query do not render them.

## Sessions

Watch mode records score changes in `~/.rustel/sessions/` by default.

```sh
rustel play song.strudel --watch --save-session debug
rustel play song.strudel --watch --no-save-session
rustel replay take.rustel-session
rustel replay take.rustel-session --export set.wav
rustel replay take.rustel-session --output silent
```

See [Sessions](sessions.md) for recording and replay limits.
`--output silent` plays the tape with no audio device, the way a server or
an ssh session does; the clock and the event protocol still run.
To show the active code in the terminal that plays the score, use `--follow`.
To render it in a separate process, pipe the score events to `watch-code`:

```sh
rustel play song.strudel --watch --score-events 2>&1 >/dev/null | rustel watch-code
```

## Hardware

```sh
rustel devices
rustel midi-list
rustel midi-monitor
rustel gamepad-monitor
rustel play song.strudel --midi-clock-out IAC
rustel play song.strudel --audio-input Scarlett
rustel play song.strudel --link
```

See [Hardware](hardware.md) for MIDI, OSC, serial, gamepads, and audio input.
For remote keypresses and screen access, use `rustel studio --remote-control`.
It binds to `127.0.0.1:9247` by default. Clients must authenticate. The protocol
is plaintext TCP; use a trusted network or an encrypted tunnel.
See [Remote control](studio.md#remote-control).

## Plugins

```sh
rustel vst
rustel vst supermassive
rustel vst serum "osc a"
rustel vst --rescan
```

`rustel vst` lists the VST3 plugins a score reaches with `.vst()` and
`.vsti()`. A name prints the parameters and presets of one plugin. The first
run tests each plugin and keeps the result in a scan cache. In a terminal,
the status line names the plugin in its test. `--rescan` empties the cache and
tests each plugin again. See [Plugins](plugins.md#the-plugin-scan).

## Csound

Install double-precision Csound 6.18 or later 6.x, then enable native
orchestras for a trusted score:

```sh
rustel play song.strudel --allow-csound
```

Studio enables native orchestras at startup. Its Permissions page switch
can turn them off for that run.

`--allow-local-orchestras DIR` also permits `loadOrc('local:voice.orc')`
inside that folder. It does not grant native execution on its own.
Remote orchestras use `--allow-import-origin` to trust their HTTPS origin.
See [Csound](csound.md) for instruments, examples and exports.

## Samples

```sh
rustel play song.strudel --allow-local-samples ~/kits
rustel samples list
rustel samples list --pack Dirt-Samples --json
rustel samples audition bd:2
rustel samples audition --stdio
rustel samples cache --list
rustel samples cache piano
rustel samples cache
rustel samples clear --dry-run
```

A score loads samples only from an allowed source.
`raw.githubusercontent.com`, `strudel.b-cdn.net`, `shabda.ndre.gr` and
`cdn.freesound.org` are allowed from the start. `--allow-sample-origin` adds
a domain or an address, and `--strict-sample-origins` turns off the four
built-in sources for what a score asks for. The default banks still load. See
[Local samples](local-samples.md) and [Security](../SECURITY.md).

`samples list` prints shipped or custom packs, sound names, variant counts, and
cache status. Pass `--json` for a machine-readable catalogue, `--pack`,
`--category`, or `--cached` to filter, and `--source` to inspect an external or
local sample map. When a remote manifest fails or times out, cached packs still
appear, `complete` is `false` in JSON, and warnings name the missing manifests.
`samples audition` plays one sound or chord immediately, or
starts a persistent `--stdio` worker for editor previews. See
[Integrations](integrations.md#sample-catalogue) for schemas and wire commands.

`samples cache` downloads the shipped packs for offline use. Repeat it to
resume an interrupted download. `samples clear` removes all downloaded samples;
`clear-score-cache` removes only score-selected samples. Both ask for confirmation.
Use `--dry-run` to preview, or `--force` for a script.

## Output and exit status

Results go to stdout; notices and errors go to stderr. `--json` selects JSON
where supported. `-v` and `-vv` add live diagnostics; `-vvv` streams live events
as newline-delimited JSON on stderr. It does not select JSON for other commands.

Use `--plain` to remove animation and styling, `--no-color` to remove styling,
and `--quiet` to hide notices and progress. `--no-input` prevents prompts;
destructive commands then require `--force`.

| Code | Meaning |
| --- | --- |
| 0 | Success |
| 1 | Evaluation, validation, invalid argument, or runtime failure |
| 2 | Command line syntax error |
| 3 | Resource limit |
| 4 | I/O failure |
| 5 | Audio failure |
| 128 + signal | Interrupted: 130 for Ctrl+C, 143 for SIGTERM |

Recoverable MIDI, serial or audio input failures can leave playback running
and return 0 on normal completion: an audio input that does not open is
retried for the whole run. An export with a refused voice returns 0 too: the
refusal is reported as `voice_refused` and the rest of the bounce plays.
Use `check` to find such a score before it is exported. Argument errors use text diagnostics, even with `--json`.

## Configuration

Data is stored in `~/.rustel`. Override it with `RUSTEL_CONFIG_DIR`, or use
`RUSTEL_SAMPLE_CACHE` and `RUSTEL_SESSION_DIR` for those directories alone.

On startup, interactive commands check for a new stable release in the
background, at most once every 24 hours. A newer version prints a notice on
stderr. Studio prints the notice only after you quit and return to the
terminal. Run `rustelup` to update.
On Windows, use `rustelup.cmd` if PowerShell blocks scripts.

Checks use GitHub's public release API. Network failures stay silent and do
not delay startup or exit. Results are cached in `~/.rustel/cache/update-check.json`.
The worker ends when Rustel exits. If a command exits before its request
finishes, the next eligible launch tries again.
Pipes, CI, JSON output, completion scripts, the `samples` commands, `--quiet`,
and `--no-input` skip checks and notices.

Read or change the preference with:

```sh
rustel config get check_updates
rustel config set check_updates false
rustel config set check_updates true
```

Settings always apply to your user account, so there is no `--global` flag.
`get` prints the saved value, or `true` when unset. `set` writes
`~/.rustel/rustel.json`, preserving other settings:

```json
{
  "check_updates": false
}
```

Disable checks for one command with `--no-update-check`, or set
`RUSTEL_NO_UPDATE_CHECK` to any nonempty value. These overrides take precedence
over the saved setting. `get` still reports the saved value.

`RUSTEL_CONFIG_DIR` moves this file and the update cache too. The settings file
is optional. Remove the setting or set it to `true` to restore checks.

```sh
rustel completions --install
rustel --version
```

Completion installation writes a shell script and prints any required setup;
it does not edit your shell configuration. See [rustelup](../rustelup/README.md)
to install, update, or uninstall.
