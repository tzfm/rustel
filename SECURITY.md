# Score execution security

Scores and prebake files are untrusted JavaScript. They execute inside
a bounded QuickJS realm, not as operating-system scripts. This document defines
the capabilities native score code receives.

## Reporting a vulnerability

Report security vulnerabilities privately. Open the **Security** tab of the
[Rustel repository](https://github.com/tzfm/rustel) and choose
**Report a vulnerability**. Include the affected version, impact, and enough
detail for maintainers to reproduce the problem. See
[GitHub's reporting guide](https://docs.github.com/en/code-security/security-advisories/working-with-repository-security-advisories/privately-reporting-a-security-vulnerability).

If the tab does not show **Report a vulnerability**, open
[an issue](https://github.com/tzfm/rustel/issues) that asks for a private
reporting channel. Do not put vulnerability details in a public issue or
discussion.

## Default boundary

- The realm exposes no filesystem, process, socket, HTTP, or environment API.
- Score-level `samples(...)` performs no I/O itself. It asks the host, and the
  host applies the policy in "Sample access" below. The library default is
  fully inert, while the command line allows four built-in sources.
- CPU, JavaScript heap, pending-job, query, and staged-effect limits bound
  score work in the realm and host.

The built-in sample library is host-owned. Enabling audio fetches its fixed
sample manifests and soundfont locations as needed, and a score has no way to
replace those destinations.

## Modules

Native scores cannot load ECMAScript modules. The source validator rejects
static imports, direct `import(...)`, and `import.meta` before execution. A
rejecting QuickJS module resolver is a separate backstop for imports assembled
at runtime through `eval` or `Function`. Neither layer resolves local paths or
remote URLs. The one exception is a script import from a trusted origin.

### Script imports

One form loads code: `await import('<url>')`, with the URL written as one
string, from an origin the host trusts. No origin is trusted by default.

```sh
rustel play song.strudel --allow-import-origin https://glossing.dev
```

Repeat `--allow-import-origin` once per origin. Studio keeps a list of its own
on the Permissions page of Settings and adds the list to the flags. Applications
embedding `Session` use `SessionConfig::score_import_access`.

The host loads the script. The realm does not:

- The transpiler lists the script URLs before the text runs. An untrusted
  origin refuses the evaluation before any request leaves the machine.
- The host fetches the script with the address rules of the sample client:
  public addresses only, redirects on the same origin, no credentials. The
  origin uses https. Only an origin which names loopback accepts http. A
  script is 1 MiB at most, and one fetch takes 8 seconds at most.
- The realm runs the text as setup code, with the limits of a prebake. The
  script gets no filesystem, process, socket, or HTTP API, and no capability
  the importing score lacks. While the script runs,
  `strudelMirror.repl.evaluate(code)` queues `code`, which then runs as setup
  code too.
- `import(url)` then resolves to an empty module. The resolver knows only the
  URLs the host ran. A URL built at run time, a `file:` URL, and an import
  inside the script stay refused.

`await import('./helpers.mjs')` loads a script from this machine. It needs
`--allow-local-scripts DIR`. The path is relative to that folder and cannot
leave it. The orchestra and sample folders do not grant script imports.

A grant covers each script on the origin. On a host with many authors, the
grant trusts all of them. A script changes when its author edits the file:
Rustel fetches the script again at each launch and does not pin its content.
A grant is a decision to run code you did not read. The sandbox limits what
the code reaches. The sandbox does not limit what the code does to your set.

## Sample access

A score's `samples(...)`, Hydra images and Hydra videos load only from an
allowed source. A server's own headers never widen the list: CORS consent
plays no part. A source is one of these:

- A domain, such as `example.com`. It allows HTTPS on the default port from
  that domain and its subdomains, at any path.
- An address, such as `example.com/kits/`. Without a scheme, it is HTTPS.
  It allows the addresses on that origin whose path is the address path or
  below it, by whole path segments. An address is the only form that allows
  another port or a server on this computer. Plain `http` needs the scheme,
  such as `http://localhost:5432/`.

The command line allows four built-in domains: `raw.githubusercontent.com`,
`strudel.b-cdn.net`, `shabda.ndre.gr` and `cdn.freesound.org`. They serve the
`github:`, `bubo:` and `shabda:` shorthands, the default banks, and the
freesound sounds that shared scores name. `--strict-sample-origins` removes
them for what a score asks for, restoring the inert policy in which nothing
a score names loads without an explicit source. The default banks still load. Embedders get the inert policy by default and opt in with
`ScoreSampleAccess::permit_builtin_sources` and
`ScoreSampleAccess::permit_source`.

More sources extend the list:

```sh
rustel play song.strudel --allow-local-samples /srv/kits
rustel play song.strudel --allow-sample-origin samples.example
rustel play song.strudel --allow-sample-origin http://localhost:5432/
```

A domain trusts every server under it. On a host with many authors, such as
a CDN or a code host, the domain trusts all of them. An address narrows the
trust to one folder. Applications embedding `Session` provide the same policy
through `SessionConfig::score_sample_access`.

Bytes already committed to the score cache serve offline reruns without a new
request. The source is checked before the cache is read, so a score with no
source for a URL cannot read bytes that another score left.

The Studio Permissions page gives the same sources and a local root. The page
adds to the command line and does not list the built-in sources. A refused
file puts its folder on the page, turned off. An edit of a row must still
allow what the row named, so a typing error cannot allow a different site. A
root from `--allow-local-samples` is used instead of the root of the page.
Studio keeps these choices in `studio.json`. A source turned off takes the
banks it allowed, and no file of theirs is read again.

### Local root

`--allow-local-samples` confines `samples('local:...')` to one canonical root.
An empty suffix selects the root itself, and a relative suffix selects a
directory below it. There is no working-directory fallback. Absolute paths and
parent traversal are refused. The selected directory must remain beneath the
root after canonicalization, and directory scans skip symlink entries. The
runtime pins an open handle to the granted root and opens samples relative to
that handle, so a filesystem rename between validation and use cannot redirect
a read outside the grant.

### Remote sources

Repeat `--allow-sample-origin` once per source. A source holds no credentials,
query, or fragment. Every manifest and audio URL reached through a sample map
must individually pass the policy, so a manifest on one source cannot pivot
fetches to a host the policy would refuse. A redirect must reach an address
that an allowed source allows, as the score could name that address itself.

Connections resolve only to permitted public addresses, with one exception: explicitly
named loopback. Loopback is available only when the allowed address names
`localhost`, a name beneath `.localhost`, or a loopback IP, and such a name
must resolve exclusively to loopback. A domain source never names loopback.
Private, link-local, carrier-NAT,
site-local, multicast, benchmarking, documentation, and selected
special-purpose address ranges are refused. This includes IPv4 TEST-NET
ranges, deprecated 6to4 relay anycast, and IPv6 discard-only, ORCHID, ORCHIDv2,
documentation, and SRv6 SID ranges. These special-purpose refusals are a
conservative fetch policy; they are not a claim that every range is unroutable.
The resolver applies this check to every connection and redirect hop.

The score-loading client sends HTTP paths to the named server. It never
converts a path such as `/file/../../secret` into a local filesystem read. A
separately launched `serve-samples` process maps requests only within its
selected root.

These flags are trust decisions: an allowed source is fetched whenever a
score asks for it. Allow only the folders and sources you intend for the
score being run.

## Hydra visuals

The default command and runtime builds include the `hydra` feature. Score
JavaScript records Hydra calls as data; the host validates their structure and
composes GLSL from its built-in function table. A renderer thread sends the
shader to wgpu and the platform's GPU driver, then reads pixels for the terminal.
The score does not receive a general GPU API, but untrusted score values still
reach shader compilation and rendering. The program size, argument count,
nesting depth, output dimensions, and frame delivery have fixed limits. A
minimal build can omit Hydra with `--no-default-features`.

Hydra images and videos from a web address are host fetches. They must pass
the session's score sample access policy, as a sample does: an allowed
source for every hop, and guarded DNS on every hop.
A response body is limited to 16 MiB for an image, before image decoding,
with separate decoded-image limits, and to 64 MiB for a video. A relative
path is read in the folder of the set, then in the local root, under the
rules of a local sample. Camera input is governed separately by
the studio's camera consent setting.

## OSC output

OSC is a host-mediated UDP send, not a JavaScript socket. By default a hap
(one pattern event) with `oscport` reaches loopback only (`127.0.0.1`, `::1`,
and the RFC 6761 `localhost` names). The live loop never performs DNS:
`oschost` must be an IP literal, so a hanging name cannot stall scheduling.

Non-loopback destinations require an explicit grant:

```sh
rustel play song.strudel --allow-osc-host 192.168.1.10
```

Applications embedding `Session` use `SessionConfig::score_osc_access`.
Unspecified, multicast, and broadcast addresses are refused even when named.
A hap aimed at an ungranted host is dropped. It does not end the set.

## MQTT output

`.mqtt()` and `.robot()` publish MQTT 3.1.1 QoS 0 messages through a bounded
background worker over `mqtt://`, `tcp://`, and `ws://`. Loopback brokers are
permitted by default. Any other IP literal requires `--allow-mqtt-host <IP>`
(or `SessionConfig::score_mqtt_access`). Hostnames other than `localhost`,
non-unicast addresses, embedded URL credentials, and TLS schemes are refused.

## WebSocket input

`websocket(url)` is a host-mediated RFC 6455 client, not a JavaScript socket.
All WebSocket connections are off by default. Evaluating a score never opens an
outbound socket unless the host explicitly permits that `ws://` address:

```sh
rustel play song.strudel --allow-websocket ws://127.0.0.1:8080
```

Repeat `--allow-websocket` once per address or origin prefix. Studio keeps its
saved addresses on the Permissions page of Settings and adds them to the
command-line flags. Applications embedding `Session` configure the same policy
through `SessionConfig::score_websocket_access`.

A refused address records itself for Studio's Permissions page and reads as `{}`
without opening a connection. Revoking an address in Studio closes the socket
and clears its value back to `{}`. Only `ws://` URLs without credentials or
fragments are accepted. Unspecified, multicast, and broadcast IP addresses are
refused both in the URL and after DNS resolution. Active connections are capped
at 8 per session, messages at 64 KiB, and parsed JSON at 32 levels of nesting
and 4,096 values. Offline Studio bounces never open WebSocket connections.

## MIDI and serial devices

The `midi` and `serial` Cargo features are host-level capabilities. The
default build and the release binaries include both features.
With these features compiled in, CLI live playback and Studio open and write
to the MIDI or serial ports a score names. Scores can also select MIDI input
ports. Serial selectors must exactly match a port enumerated by the operating
system; an empty or `default` selector uses the first listed port. There is no
additional per-score command-line grant. When access to those devices is
inappropriate, do not play untrusted scores live, or use a build without these
features.

The score receives only patterns and controls. Device enumeration,
opening, scheduling, and I/O remain in bounded native host code, and no
general device API is installed in QuickJS. MIDI and serial failures are
reported and dropped without ending the set. One-shot query, validation, and
offline render routes do not open these external outputs.

## Csound orchestras

Native Csound execution requires the library. The one-shot commands require
`--allow-csound`. Studio enables native orchestras at each start. Its
Permissions page switch can revoke that permission until Studio closes.
The switch affects later evaluations. A playing orchestra continues until
playback stops or another score is accepted. Studio does not save this switch.
An orchestra runs through the native library in the host process. Its opcodes
can read files, write files, load native libraries and start processes with
the rights of the user. QuickJS limits do not contain those operations.
Enable it only for scores and orchestras you trust.

`loadOrc` fetches HTTPS text only from a granted import origin. Redirects
stay on that origin and use the same network address checks as script
imports. `--allow-local-orchestras DIR` confines the host's orchestra text
loader to that canonical folder. These grants control loading, not what a
compiled orchestra can do. Inline `loadCSound` code also requires the
Csound permission.

The host loads double-precision Csound 6.18 from system library locations,
or from `RUSTEL_CSOUND_LIBRARY` set by the host environment. A score cannot
change that library path. Native synthesis runs on a worker thread in the
same process. A native fault can end the host.

## Plugins

The `vst` Cargo feature is a host-level capability. The default build and the
release binaries include the feature. With the feature compiled in, live
playback, Studio and offline render load the VST3 plugins a score names with
`.vst()` or `.vsti()`. A plugin is native code and runs with the rights of the
user, outside the QuickJS realm and its limits.

A score selects a plugin by name only. The host compares the name with the
plugin bundles in the plugin folders: the standard VST3 folders of the system,
or the folders of `RUSTEL_VST3_PATH`, and the folders set in Studio. A score
has no way to add a folder, to name a file path, or to supply plugin code. A
preset name is compared with the `.vstpreset` files in the preset folder of the
plugin in the same way. A score sets parameter values from 0 to 1 and sends
notes. There is no additional per-score command-line grant. When a score from
an unknown source must not start the plugins on the machine, do not check, play
or render the score, or use a build without the feature.

The scan of the plugin folders loads each bundle in a process of its own, so
a plugin fault at the scan ends that process and not the host. The scan
process has the rights of the user, as the host has: the process is no
sandbox. The scan process writes the names of the plugins to a file with a
random name in the temporary folder of the system, and the host reads and
removes the file. The audio of a plugin runs in the process of the host, as
in most DAWs: a plugin fault during a set then ends the host. Studio and
`rustel vst` load each bundle in the plugin folders one time for the scan: a
plugin in the folders runs also when no score names the plugin. `check` loads
each plugin that a lane names, as an export does. `query` and `validate` load
no plugin.

## Remote sample cache

An allowed source authorizes validated manifests and audio from it to be
kept in a bounded persistent cache. Authorization is checked before each
cache read or write. Invalid responses are not committed, and an invalid entry
in the dedicated score namespace is removed before one network retry. Local
sample files are read in place and never copied into this cache.

Manifest and audio responses use separate cache identities even when they name
the same URL. A decoder for one kind therefore cannot reject or remove a valid
entry belonging to the other.

Score-selected entries have their own `score` namespace beneath the sample
cache base. The namespace admits at most 4,096 entries and 512 MiB. Each
`SampleLibrary`, normally one Session, adds at most 2,048 entries and 256 MiB.
Cache hits do not consume the per-Session allowance. Admission is charged
before a new entry is opened or written.

Quota admission does not evict valid entries on behalf of a score. When either
ceiling is full, validated bytes remain usable for the current run but are not
persisted. This prevents one score from displacing resources needed by a later
offline render. Entries from the earlier shared cache layout are considered
only after authorization and validation, then copied into the bounded namespace
when its limits permit. The shared copy is retained because that layout also
contains pinned and host-trusted data whose provenance cannot be recovered from
its filename.

`RUSTEL_SAMPLE_CACHE` selects the sample cache base. Otherwise the runtime
uses `cache/samples` under `RUSTEL_CONFIG_DIR`, or `~/.rustel/cache/samples`
by default (with `USERPROFILE` as the Windows home fallback). Without a home
or configuration override it uses the operating-system temporary directory.
Score-selected entries live in the `score` child directory.

Run `rustel clear-score-cache` and confirm, or pass `--force` in a script, to
remove the score namespace and prevent old shared-layout entries from being
imported again. Trusted built-in sample data
is left intact. Applications embedding the runtime get the same location and
operation from `rustel_runtime::score_sample_cache_dir()` and
`rustel_runtime::clear_score_sample_cache()`.

`rustel samples cache` pre-fetches the pinned, hash-verified default pack
files into the trusted cache; `rustel samples clear` empties everything that
was downloaded, score-selected entries included, and is the wider of the two
removals. Neither widens what a score may fetch: both work on data the host
chose to store.

## Local sample server

`serve-samples` is a host-selected browser bridge, not a capability available
to score JavaScript. It listens on loopback by default, and binding it to a
network interface is an explicit host decision. Browser reads require an exact
origin: `https://strudel.cc` by default, or the origins named with
`--allow-origin`. Requests must also carry the listener's permitted `Host`
authority. This policy is separate from the native score capability allowed by
`--allow-sample-origin`.

The server exposes only visible `.wav`, `.mp3`, and `.ogg` files beneath its
pinned root. Plain and percent-encoded parent traversal, absolute paths,
escaping symlinks, and Windows alternate data streams are refused. Confined
file symlinks are available only when the platform enforces them atomically,
and other platforms skip them. Request, scan, manifest, handler, file-size,
and in-flight body limits are documented in [Playing your own
samples](docs/local-samples.md#playing-local-samples-in-a-browser).

## Studio remote control

Remote control is a host-selected Studio listener, not a capability available
to score JavaScript. It is off by default. Start it with
`rustel studio --remote-control` or from the Options menu in Studio. It
listens on `127.0.0.1:9247` unless you select another address. Binding it to
a network interface is an explicit host decision. A build without the
`remote-control` Cargo feature has no listener.

The token grants full control of the Studio interface. Studio handles a key
from an authenticated client like a key from the terminal, and `screen`
returns the text and colors on the screen. A client can therefore edit, run,
and save the score, export audio to a file path that it types, paste the
host clipboard into a text field and read it from the screen, reveal the
token in the remote-control panel, and quit Studio. Give the token only to
people and programs that you trust with your keyboard.

The connection is plaintext TCP. The protocol does not encrypt data, and the
client cannot verify the listener. An observer on the network path can read
the token, the keys, and the screen. A different program that listens on the
same address receives the token that the client sends. For a connection from
another machine, keep the listener on loopback and use an encrypted tunnel
such as SSH.

Without a custom token, Studio generates a new random 60-bit code each time
the listener starts. The code stops working when the listener stops. Studio
writes the code to a temporary file that only the current account can read,
and removes the file when the listener stops. A custom token, set with
`--auth-token` or in the remote-control panel, has 4 to 256 ASCII characters
without spaces and does not change when the listener restarts. Use a long
random value. `--auth-token` also exposes the token in the process
arguments, so do not use it on a shared machine.

The listener serves at most 8 connections at a time and answers `err busy` to
any other. A command line is limited to 1024 bytes. A connection must
authenticate within 3 seconds, and a failed attempt closes it. After a
connection ends without authentication, the listener pauses 200 ms before it
serves a new connection. An authenticated connection closes after 60 seconds
without a command.

The limit of 8 includes connections that have not authenticated. A program
that can connect to the listener can use all 8 without the token. It opens a
new connection each time the listener closes one. While it does this, a new
client gets `err busy`, even when it has the correct token. Clients that
authenticated earlier continue to work, and the keyboard in the Studio
terminal is not affected. Select a listener address that only trusted
programs can reach.

## Host inputs

Paths supplied directly as CLI arguments (score files, prebake files, session
files, and render destinations) are selected by the person running the process
and sit outside the score boundary.
