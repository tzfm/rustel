# MIDI, OSC, and serial hardware

Live playback and Studio can send a score to local audio and hardware together.
The default build and the release binaries include live audio, MIDI, OSC, and
serial output. To build from source:

```sh
cargo build --profile local -p rustel
```

A build with `--no-default-features` leaves these routes out. The
`device-audio`, `midi`, `osc`, and `serial` features add them back. See
[building](building.md).

The playback flags below use `rustel play`, not `rustel trace`.
`query`, `validate`, and offline rendering do not open output devices.

## Finding MIDI devices

```sh
rustel devices
```

Inputs and outputs have separate lists. Select a port by index or a distinctive,
case-insensitive part of its name. Studio detects newly connected ports.

On Linux, MIDI needs access to `/dev/snd/seq`. If access is denied, add your
user to the `audio` group, then log in again:

```sh
sudo usermod -aG audio "$USER"
```

## MIDI output

`.midi()` sends a pattern to MIDI in place of local audio:

```javascript
$: note("c3 e3 g3 b3").midi('IAC Bus 1')
$: note("c3 e3").midi(0)
$: note("c a f e").midiport("<0 1>").midi()
```

Either quote style works for device names. `.midi()` defaults to output 0.
A blank selector is refused. Per-event `midiport` overrides the `.midi()`
selector. A pattern with only `ccn` and `ccv` sends control changes and no
sound. The control named first sets the rhythm: `ccv("0 .5 1").ccn(1)` sends
three values a cycle, `ccn(1).ccv("0 .5 1")` only the first. To hear a pattern
and send it to MIDI too, stack the two:

```javascript
$: stack(note("c3 e3"), note("c3 e3").midi())
```

Supported controls include `midichan`, `velocity`, `ccn`, `ccv`, `progNum`,
`midibend`, `miditouch`, `midicmd`, NRPN (`nrpnn`, `nrpv`), and CC messages
from `midimap`. SysEx (`sysex`, `sysexid`, `sysexdata`) and `polyTouch` are
not sent.

An NRPN needs both controls. `nrpnn("1:8")` names the parameter as two bytes,
and `nrpv("123")` gives the value, or `nrpv("1:8")` for a value with a fine
byte. Each byte is from 0 to 127. The NRPN goes out as CC 99 and 98 with the
parameter, CC 6 with the value, CC 38 with the fine byte when there is one,
then CC 101 and 100 at 127, which deselect the parameter.

A `ccn`, `progNum`, `nrpnn` or `nrpv` value that fits no MIDI message is not
sent. The note still plays. `rustel check` and a MIDI export name the value.

### Publishing a virtual output

On macOS and Linux:

```sh
rustel play song.strudel --midi-virtual rustel
```

Use `.midi('rustel')` in the score. Repeat the flag for more ports.
Windows cannot publish a virtual WinMM port. Use an installed loopback driver.

## MIDI input

```sh
rustel midi-monitor MiniLab
rustel midi-monitor MiniLab --learn
```

`--learn` prints an expression for the first control moved, then exits.
`--json` prints one object per message. `--timing` includes clock and
active-sensing messages.

```javascript
const cc = await midin('MiniLab')
$: note("c2 c3").s("sawtooth").lpf(cc(74).range(200, 8000))
```

Use `cc(74, 2)` to read channel 2; channels are 1-16. When the input is not
plugged in, `rustel play` says so and plays on. Each control stays at its low
value until you plug the input in. Studio does the same when no input is
plugged in at all. When there are other inputs, Studio refuses the update and
lists them. `rustel export` and `rustel query` open no input, so each control
stays at its low value there. Scores can read CC values and note hits. Pitch
bend, aftertouch, program changes, and clock appear in the monitor but cannot
be read by a score. `midikeys` uses its length argument, not note release.

Studio can use learned pads to launch scenes. A MIDI knob or fader can move
a [slider](studio.md#sliders). The sliders page of Settings has 12 slots.
Slot N drives slider N of the playing score. No slot has a default control.
Press Enter on a slot, then move the knob. The slot keeps the CC number and
channel of that knob. Press `t` to change the knob mode: scaled (the
default), jump, or relative. Use relative for binary-offset encoders.

A button or pad can also run any studio action. On the keybinds page of
Settings, press Enter on a row, then press the button. The row answers to
the message beside its chord: a note with velocity, or a CC crossing the
line at 64, so a swept knob fires once per crossing. A button that
latches, sending a note-off for its second press, fires on that press
too: a note held past the length of a hand's release ends in a new press,
not a release. A CC button that toggles between 127 and 0 fires on both
presses the same way. The Maschine transport works this way in MIDI mode.
Studio listens on every MIDI input that Devices lists, as pads do. A bound
note never sounds through `midikeys`. Delete on the row clears the message
along with the chord override.

## MIDI clock

```sh
rustel play song.strudel --midi-clock-out MiniLab
rustel play song.strudel --midi-clock-in MiniLab
```

Output sends 24 pulses per beat, plus Start, Continue, and Stop messages.
Input follows the external tempo and overrides `setcps` while clock arrives.
An incoming Start does not start playback. A clock without a Start message
sets tempo without setting song position. A clock that sends Stop, or is
silent for half a second, is dropped, and the score's own tempo plays again.
Rustel does not follow its own clock out when a virtual port or a device sends
it back, and a message says so.

In Studio, press Ctrl+P and use Tab to select the `midi` tab. The `clock in`,
`clock out`, and `offset` rows are below the port list. Left and Right step a
clock row through `none` and the ports ticked for that direction. On a port
row, Left and Right select the `in` or `out` box and Space ticks it. The
`offset` row and per-port `offset` column adjust MIDI output latency in
milliseconds (`-` sends earlier, `+` delays) for both `.midi()` onsets and MIDI
Clock Out.

Use `midi-monitor PORT --timing`
to inspect traffic. To send transport messages from the score instead:

```javascript
$: midicmd("clock*96, <start stop>/2").midi('IAC')
```

At four beats per cycle, `clock*96` sends 24 pulses per beat.

## Link

```sh
rustel play song.strudel --link
rustel studio song.strudel --link
```

Ableton Link shares tempo and the play and stop states over the local
network, between participants such as DAWs and rustel itself. Rustel finds
the other participants on its own; no address is given. Participants on
this machine count too: they are found over loopback, with no network.

The session that started first leads. Rustel joins a session that is
already running and takes its tempo and grid. A participant that starts
after rustel joins the rustel session the same way.

A session that is playing starts rustel, and a session that stops stops it.
When rustel starts or stops, the session is told the same: `rustel play
--link` starts a stopped session. A run that the session stops ends with exit
status 0. A tempo from a fresh evaluation is given to the session, and a tempo
change made elsewhere is followed. The Link session and the MIDI clock in do
not run at the same time: join the session, and the clock in is released.
Select a clock in, and Studio leaves the session.

macOS asks once, the first time, to let rustel take incoming network
connections. Answer yes: that is what lets the other participants reach it.

The session is off at each start. In Studio, the `link` tab of the Devices
panel holds the checkbox.

## Gamepad

```javascript
const gp = gamepad(0)
$: note("c a f e").mask(gp.a)
$: s("bd*4").mask(gp.tglA)
$: note("c3").s("sawtooth").lpf(gp.x1.range(100, 4000))
```

Use `gamepad(0)` through `gamepad(3)` in connection order. Reconnecting a pad
with the same name retains its slot.

- Buttons: `a b x y`, `lb rb lt rt`, `up down left right`, `l3 r3`, `start back`.
  They read 1 while held. `tglA`, `tglLB`, and other `tgl` names toggle on press.
- Sticks: `x1 y1 x2 y2` range from 0 to 1, centred at 0.5.
  `x1_2 y1_2 x2_2 y2_2` range from -1 to 1.
- `gp.btnSequence(['down', 'right', 'a'])` reads 1 for two seconds after
  that sequence.

```sh
rustel gamepad-monitor --duration 10
```

Studio lists pads in the devices dock. A stick can also drive a slot on the
sliders page (see [MIDI input](#midi-input)). Press Enter on a slot, then push the stick
fully. The slider moves while you hold the stick. A larger push moves it
faster. Pattern queries run ahead of playback, so short taps
can be missed. Hold a button through the notes it should enable.

With no pad, or without the `gamepad` feature, buttons read up and sticks
read centred. Linux builds with this default feature need `libudev` headers:

```sh
sudo apt-get install -y libudev-dev pkg-config
```

See [building](building.md) to omit gamepad support. `--all-features` enables it.

## Audio in

Select an input in Studio's Devices panel, or name it for live playback:

```sh
rustel play song.strudel --audio-input Scarlett
```

```javascript
$: s("in").lpf(2000).room(.5).delay(.3)
```

`--input` is an alias. Select by device name or a part of it. No input opens by
default. Studio opens a selected input even while stopped. Its mixer `in`
fader adds up to +48 dB. Select `none` to release it.

`in` reads channel 0; `in:1` reads channel 1. Each voice is mono. Use two panned
lanes for stereo. Channels above `in:15` are refused. Studio also checks
literal channels against the open device. CLI playback reads silence for a
channel the device lacks. With no input open, all valid input references are
silent.

Input latency is automatic. Failed streams retry with increasing delays.
`fit`, `begin`, `end`, `speed`, and `loop` do not transform live input.
`note` does not retune it. `seg` and `clip` can gate it; `chop` and `rev`
affect events, not the incoming waveform.

## OSC

`.osc()` sends timed `/dirt/play` bundles to `127.0.0.1:57120`:

```javascript
$: s("bd sd").osc()
```

An argument changes the port. `oschost` and `oscport` also accept patterns.
A non-loopback destination needs an explicit grant:

```sh
rustel play song.strudel --allow-osc-host 192.168.1.10
```

```javascript
$: s("bd sd").osc().oschost("192.168.1.10")
```

Hostnames, multicast, broadcast, and unspecified addresses are refused.
`localhost` and a name that ends in `.localhost` are the exception: they mean
127.0.0.1.

Each bundle is sent about half a second before its time and cannot be taken
back. A saved edit, a moved slider, or a tempo change therefore reaches OSC
up to half a second after it reaches the audio. A tempo change can repeat or
skip notes where the old timing ends.

### Setting up a SuperDirt receiver

Install SuperCollider and its SuperDirt and Dirt-Samples quarks. In
SuperCollider, install once, then start SuperDirt:

```supercollider
Quarks.install("SuperDirt");
Quarks.install("Dirt-Samples");
// After installation:
SuperDirt.start;
```

Run the OSC score after SuperDirt finishes starting. Do not call
`SuperDirt.start` inside your own server boot callback: it reboots the server.

### Changing SuperDirt effects during a note

Use `.sdbus(busid, control, value)` with `.superdirt()` to modulate a
SuperDirt effect while a note is sounding:

```javascript
$: s("sawtooth")
  .note("c2")
  .slow(2)
  .sdbus(0, "lpf", "300 1200 2400 600")
  .superdirt()
```

`.sdbus()` assigns the named control to SuperCollider control bus `c<busid>`
in `/dirt/play` and attaches the bus value pattern. The bus is a whole number
from 0. A note with any other bus is an error and is not sent. `.superdirt()`
sends `/dirt/play` only when a note starts (port 57120 by default) and sends
`/c_set` updates to scsynth (port 57110 by default, or the optional second
argument of `.superdirt(port, busPort)`) on note onset and whenever the bus
value changes during the note. Both ports share the same host policy as
`.osc()`: loopback is allowed by default and other IP literals require
`--allow-osc-host`.

## Serial output

```javascript
$: note("60 64").serial(115200, true, false, '/dev/ttyACM0')
```

Arguments are baud, CRC, short field names, and port. Defaults are 115200,
no CRC, full names, and the first enumerated port. An explicit name must
exactly match an enumerated port, such as `/dev/ttyUSB0` or `COM3`.
Other paths and aliases are refused. Empty or `default` selects the first port.

Ports open on first use. Disconnects, late messages, and full queues are
reported without stopping the set. A port keeps its baud until the set
restarts. Use one consistent selector for each port.

Writes are queued about half a second ahead, as OSC bundles are sent. An edit
reaches the port up to half a second after it reaches the audio.

### Testing serial output without a microcontroller

Use an enumerated USB-serial adapter. On Windows, a com0com pair works if
its ports appear in the system list. Read the peer port at the same baud.
Pseudo-terminal paths from `socat` are not accepted on Linux or macOS.

## WebSocket input

`websocket(url)` connects to a `ws://` WebSocket server and turns the latest
JSON message into a continuous pattern:

```javascript
const sensor = websocket('ws://127.0.0.1:8080')
$: s("sawtooth").note("c3 e3 g3").lpf(sensor.fmap(m => m.cutoff ?? 800))
```

Before the server sends valid JSON, the pattern reads `{}`. Malformed JSON
leaves the previous value in place. When the server disconnects, rustel retries
with an increasing delay.

WebSocket connections are off by default. Allow each address on the command
line with `--allow-websocket`:

```sh
rustel play song.strudel --allow-websocket ws://127.0.0.1:8080
rustel studio song.strudel --allow-websocket ws://192.168.1.25:8080
```

Repeat `--allow-websocket` for multiple servers. Allowing an origin such as
`ws://127.0.0.1:8080` also allows paths under it such as
`ws://127.0.0.1:8080/sensor`.

In Studio, a refused address appears on the Permissions page of Settings as a
`socket` row turned off. Press Enter or Space on that row to connect right away
and save the address. Press Space again to disconnect and reset the pattern
back to `{}`.

Only `ws://` is supported. Messages are capped at 64 KiB and 32 levels of
nesting, and a session holds at most 8 active WebSocket connections. Offline
bounces in Studio do not open WebSocket connections.

## Output latency

If sound crackles, increase **audio out latency** in Settings ▸ General ▸ Audio out,
or set a buffer size:

```sh
rustel play song.strudel --buffer-frames 256
```

Studio accepts the same flag. The range is 32-16384 frames. Larger buffers
add latency. Automatic requests 128 frames, or 2048 inside WSL.
Studio's arrows offer automatic and 32-2048; other valid values are retained.
The stream report shows the size the device grants.

A small buffer leaves little time for each callback: 32 frames at 48 kHz is
0.67 ms. The reverb (`room`) does one larger step every 2048 frames. At 32 or
64 frames that step can take longer than one callback, and Studio then shows
the hint to raise the audio out latency. With reverb in the score, use 128
frames, or 64 on a fast machine.

On Linux through PulseAudio or PipeWire, a busy CPU can click the output even
when rustel's own DSP is quick: the audio server drives the device on a
normal-priority thread, and a saturated core delays it past its buffer. A
server with a realtime grant, which rtkit provides, holds the output clean
at any buffer size. rustelup offers to install rtkit when it finds a system
that runs such a server without it; to install it by hand:

```sh
sudo apt-get install -y rtkit
```

Without one, a larger buffer is the cushion: on a small machine such as a
Raspberry Pi 3, a fully loaded CPU clicked at 512 and 1024 frames in testing
and held clean from 2048 up. Studio's audio out latency row is the same
setting.

A laptop in a power-saving mode keeps the CPU clock low for short, regular
work such as an audio callback, and it changes the clock often. The same
score can then need two to four times the DSP time, and some callbacks miss
their deadline. A larger buffer does not fix that. When callbacks keep
missing their deadline, or the DSP load stays above 70%, for three seconds
in a power-saving mode, Studio shows a hint to set the power mode to
performance. Studio reads the mode on Linux and Windows. Performance mode
uses more power, so the battery runs down sooner and the fan can run more.

Select the performance mode in the system power settings. On Linux with
power-profiles-daemon, you can also run:

```sh
powerprofilesctl set performance
```

On Linux without that service, set the CPU governor. On Ubuntu, `cpupower`
comes in the `linux-tools-generic` package.

```sh
sudo cpupower frequency-set -g performance
```

CoreAudio and ALSA adjust the callback buffer. WSL usually needs automatic
or larger. WASAPI shared mode keeps the device period; requests below that
period cannot reduce latency. Larger requests add buffer space.

`RUSTEL_LIVE_BUFFER_FRAMES` overrides automatic.
`RUSTEL_MAX_LIVE_LATENCY_MS` sets the accepted latency ceiling, from 50-5000 ms.
The default is 250 ms, or 2000 ms inside WSL. Live playback stops when the
output buffers more than that, so a large `--buffer-frames`, 8192 or more
with most devices, needs the ceiling raised.

## Finding what makes a machine slow

A machine that plays badly is usually short on one of four things. Check them
in this order: each has a symptom that names it, and a command that confirms
it.

```text
power  -> priority -> time  -> speed
starved   no realtime  small    slow
supply    for the      buffer   CPU
          audio graph
```

Power first. A small board such as a Raspberry Pi lowers its clock when its
power supply sags, and half clock turns a comfortable score into a struggling
one. A cool chip that runs slow is the tell: the temperature is fine and the
machine is still starved. On a Raspberry Pi, run:

```sh
vcgencmd get_throttled
vcgencmd measure_clock arm
```

`0x0` is healthy. Anything else names the problem: bit 0 set is under-voltage
now, bit 1 an ARM frequency cap now, bit 2 throttling now, and bits 16 to 18
say one of those happened earlier in this boot. A clock far under the board's
rated speed while the machine works confirms it. The fix is a supply that
meets the board's rating and a short, thick cable, not a setting. A laptop in
a power-saving mode behaves the same way; see the hint above.

Priority second. Through PulseAudio or PipeWire, another program's busy CPU
can click the output even when the score is light, because the server drives
the device on a thread that busy work can delay. See the realtime grant and
buffer cushion under "Output latency" above. `pw-top` shows the stream's
quantum and an error count that climbs while the graph misses.

Time third. A small buffer leaves little room for a slow turn. Raise the audio
out latency one rung and listen: cleaner at 2048 than at 256 says the machine
needs the room, and the sections above say why.

Speed last, and only now blame the score. `rustel doctor --json` reports the
DSP kernels the machine selected. It opens a silent stream of its own, so its
deadline misses are not the misses of your set. The studio log names its own
trouble: "the producer fell behind the audio clock" says scheduling could not
keep the ring fed, and "replacement prefill finished after its takeover" says
an edit outran its window. A score that needs more than the machine has slows
at the same place every time, rather than at random.

## Trust boundary

The default build and the release binaries include the `midi` and `serial`
features. With these features, live scores can access the MIDI and serial
ports visible to the user without a separate grant. Play only scores that you
trust with those devices, or use a build without these features. Non-loopback
OSC and MQTT destinations always need `--allow-osc-host` or `--allow-mqtt-host`,
and `websocket(url)` always needs `--allow-websocket` or a grant in Studio
Settings.
These routes do not provide general JavaScript device, socket, or filesystem
access. See [SECURITY.md](../SECURITY.md).
