# Playing your own samples

Grant the score a sample folder:

```sh
rustel ~/songs/tune.strudel --watch --allow-local-samples ~/my-samples
```

```javascript
samples('local:')
$: s("kick*2 snare").gain(0.8)
```

No server is needed. Without the grant, `local:` cannot read files.
`rustel check tune.strudel --allow-local-samples ~/my-samples` waits up to
five seconds for imports, then checks sound names from completed libraries.
`--no-samples` omits sound-name checks.

## Source registration history

A sample map above 4 MiB is refused. Source history keeps up to 32 MiB of
unique map text. When old history is removed, the registered banks and audio
stay.

## In the studio: the set's own folder

Audio in the set folder appears under `set` in the Samples browser.
No `samples()` call or flag is needed. `rustel replay` of a tape in the set's
`sessions` folder plays these samples too.

| File | Score |
| --- | --- |
| `deep_bass.wav` | `s("deep_bass")` |
| `kicks/1.wav`, `kicks/2.wav` | `s("kicks")`, `s("kicks:1")` |

Audio files directly in the set folder form one bank. This bank has the name
of the set folder. A file also plays by its filename without the extension
when that name has only letters, digits, `_`, and `-`. A filename does not
replace a bank name or a built-in synth name such as `sine`. If two files
have the same name, that name does not play. Use the bank name and an index.
A bundled sound also comes first: see
[A file with the name of a bundled sound](#a-file-with-the-name-of-a-bundled-sound).

Studio skips `sessions/` and `exports/`. Press **Ctrl+S** to find added or
removed files. Set samples override imported banks with the same name.
An explicit `samples()` definition in the score keeps its own name override.

The `recordings` bank is Studio-only. For CLI playback, grant the recordings
folder and load it with `samples('local:')`; use the resulting folder bank names.

To delete a local sample, select it and press **Alt+D**, then **Enter**.
Expand a multi-file bank with Right first. **Esc** or another browser action
cancels. Deletion is permanent, including in imported local folders, and it
also removes the decoded copy that rustel keeps of the sound to load it
faster. A file you delete outside rustel keeps that copy until you clear the
sample cache. Later indices move down: after deleting `kick:0`, the old
`kick:1` becomes `kick:0`. Downloaded packs and score-defined sources cannot
be deleted here.

## Imported sources: folders and packs every set sees

Open Settings ▸ Samples:

| Key | Action |
| --- | --- |
| `a` | Add a folder, URL, or shorthand |
| Space | Enable or disable |
| Enter | Refresh the source |
| `r` | Alias one of the source's banks |
| `d` | Remove the source; keep its files |

You can also drop an audio file or folder onto Studio.

| Shorthand | Source |
| --- | --- |
| `github:user/repo` | Repository `strudel.json` |
| `https://github.com/user/repo` | Same as `github:user/repo` |
| `github:user/repo/branch/folder` | `strudel.json` in that folder |
| `bubo:drum` | `github:Bubobubobubobubo/dough-drum` |
| `shabda:bass,kick` | Samples searched by word |
| `shabda/speech/en-US/m:music,vocode` | Speech; optional language/gender default to `en-GB/f` |

Shabda sample results are random and cached. Refresh to get a new selection.
Source priority is set folder, imported sources, General MIDI fonts, then
bundled banks. The browser shows each bank's source.

In Settings ▸ Samples, `r` aliases a user-imported bank without renaming its
files. Restore the original name to remove the alias. **fetch imports**
downloads used samples before playback. **cache all** downloads all remote
packs; **refresh all** refreshes their lists. **clear cache** needs Enter
twice. Click the `⇣` chip to see download jobs.

Set folders and Studio imports work only in rustel. To use local audio in a
browser, [serve the sample folder](#playing-local-samples-in-a-browser).

## Why `local:` and not a path

Use `samples('local:')` for the granted folder. `samples('./drums')` is not a
local filesystem grant.

## Selecting a folder safely

```javascript
samples('local:')
samples('local:808')
```

The second form selects a subfolder. Absolute paths, `..`, paths outside the
grant, and symlink entries are refused or skipped. There is no fallback to
the working directory.

Studio can refuse an update for a sound that you added after it read the
folder. It then reads the folder again. Press **Ctrl+S** again to play the
sound.

## A sample map in the folder

```javascript
samples('local:q.json')
samples('local:kits/808/q.json')
```

A path to a file reads that file as a sample map, as a URL does. Entries are
relative to the map's folder. An entry that starts with `/` is relative to the
granted folder. A `_base` path goes in front of each entry: with the `_base`
`kits/808/`, the entry `k0.wav` is `kits/808/k0.wav`. Entries and `_base` can
also be `http(s)` URLs, under the usual source grants. Names are file names as
written, so `C#3.wav` is one file. A map with an entry outside the grant is
refused as a whole: none of its banks load, and the refusal names the entry.
The map must be 4 MiB or less. A map from the network cannot read local files.

A map can name a file that does not exist. The other files of the map play,
and `rustel check` names the missing file when a note asks for it.

## How a folder becomes banks

```text
my-samples/
  kick/   k0.wav  k1.wav  k2.wav
  snare/  s0.wav  s1.wav
```

The parent folder names the bank. Files sort by filename, so `kick:1` is
`k1.wav`. Scans use `.wav`, `.mp3`, `.ogg`, `.oga`, and the sound of `.mp4`,
`.m4v`, `.mov`, `.mkv` and `.webm` video files. Hidden folders are skipped.
Local files stay on disk and are not copied to the remote cache.

A file also plays by its filename: `s("k1")` is `kick/k1.wav`.

## A file with the name of a bundled sound

```text
my-samples/
  hits/   boom.wav  clap.wav
```

rustel has a bundled `clap`, and it comes before the file. `s("clap")` plays
the bundled sound, and rustel tells you which name plays your file:

```text
clap plays the bundled sound, not clap.wav - hits:1 plays your file
```

You see this line in `rustel check`, in an export, in live play, and as a note
on the word in Studio. To play your file, use `s("hits:1")`. To give your file
the short name, put it in a folder with that name. A folder comes before a
bundled sound, so `clap/clap.wav` plays as `s("clap")`.

## A score that uses a local sample server

For `samples('http://localhost:5432')`, run a server and allow its address:

```sh
rustel play song.strudel --allow-sample-origin http://localhost:5432
```

Each run asks the server again for its map and its sounds, and rustel keeps
no copy of them in its cache. A changed folder plays as it is now.

A failed URL never grants access to local files.

## Playing local samples in a browser

Serve a folder containing only audio intended for browser access:

```sh
cd ~/my-samples
rustel serve-samples
```

Use `samples('http://localhost:5432')` in the browser. The default listener is
`127.0.0.1:5432`. `--port` changes the port. `--host 0.0.0.0` exposes it to
other machines.

Only the file types a scan uses are served: WAV, MP3, OGG, and the video
types above. The default browser grant is exactly
`https://strudel.cc`. `--allow-origin` replaces that default; repeat it for
each required origin:

```sh
rustel serve-samples \
  --allow-origin https://strudel.cc \
  --allow-origin http://localhost:3000
```

An origin has a scheme, host, and optional port, with no path. Other browser
origins receive HTTP 403. Clients without an `Origin` header can still read
files. Requests must use the listener's host and port; loopback also accepts
`localhost` names.

`--allow-origin` grants browser access to this server. The separate
`--allow-sample-origin` grants native score fetches. Neither implies the other.
Remote fetches restrict private and special-purpose addresses; explicitly
named loopback servers are allowed. See [Sample access](../SECURITY.md#sample-access).

Files above 128 MiB and scans above 16,384 audio files are refused. Escaping
symlinks are refused; systems without atomic path confinement skip all symlinks.

## Sharing a set built on local samples

Choose **File ▸ Copy samples into the set**, then share the set folder.
This copies banks used by its scores without changing those scores.
It does not download missing files or overwrite samples already in the set.

Incomplete banks and keyed banks such as `piano` are reported and skipped.
For an incomplete bank, play it once or enable **fetch imports**, then retry.
Alternatively, share the sample folder and let the recipient grant it with
`--allow-local-samples`.
