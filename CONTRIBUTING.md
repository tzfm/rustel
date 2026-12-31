# Contributing

Rustel is a native Rust live-coding music engine. It runs six score
languages, each named by its file extension: [Strudel](https://strudel.cc)
(`.strudel`), Tidal (`.tidal`), Mondo (`.mondo`), KabelSalat (`.kabel`),
mini-notation (`.mini`), and experimental SuperCollider (`.scd`).
Preserve event timing and sound when you change the implementation.
Both are part of the engine's compatibility contract.

See [Coding style](CODING_STYLE.md) for guidance on naming, comments, module
boundaries, tests, documentation, and attribution.

## Pull request descriptions

All contributors, including maintainers, must use the
[pull request template](.github/pull_request_template.md). Read this guide
and the linked guides that apply to your changes. Check the box to confirm
that your pull request follows them.

Keep pull request descriptions short, well-formatted, and easy to scan. Give
them air: short sentences or a few light bullets with blank lines between
ideas. Avoid long-form walls of text that overwhelm readers and make them skip
the description.

Write only what changed and why, in language anyone following Rustel can read,
not only deep technical reviewers. Leave out routine filler like "Changelog:
yes" or "ran fmt / clippy / tests". A brief before-and-after number is helpful
for performance work.

A short demo video is optional, but we strongly recommend attaching one to
the pull request description. Show the feature in use. For a bug fix, show
the problem first, then repeat the same steps with the fix. Include sound
when it helps. Use short on-screen labels to explain what is happening and
what to watch or listen for.

When a PR fixes a bug or follows up on a report that meaningfully helped the
change, credit the reporter with a `Co-authored-by:` line in the PR description
as a mark of respect and appreciation.

Use `fix/<topic>` or `feat/<topic>` branch names and short, one-idea commits.
Only add an `Unreleased` changelog entry for a significant user-visible change,
and keep that section tight.

## Keeping changes lean

The same restraint applies to code, comments, and tests. Add something only
when it is genuinely needed.

Fit new work into the existing architecture instead of bolting it on. Give each
rule one owner, keep dependencies pointing from caller to owner, and bring up a
refactor before working around the design. Keep the codebase native Rust unless
performance and context clearly justify another language, and check with a
maintainer before adding vendored or third-party code.

Prefer native score evaluation for new score features. A session that uses
only native scores can run without starting QuickJS, the JavaScript engine,
or allocating its heap. Keep the JavaScript fallback for expressions the
native evaluator cannot handle. Both paths must preserve timing and sound.

To verify native support, evaluate and query a representative score in a
fresh session. Check that `session.score_engine()` returns
`Some(ScoreEngine::Native)` and `session.script_engine_started()` stays
`false`. See the [score comparisons](crates/runtime/tests/native_tier.rs).

In Studio, every new feature must work in Vim mode following the existing Vim
patterns. Reuse and improve existing TUI components rather than adding parallel
ones.

Write comments only when the code cannot speak for itself, such as units,
invariants, safety contracts, or a non-obvious decision. Keep them short and
avoid long test comments.

Write tests only when they guard real, observable behavior or a real
regression. Reuse existing tests when practical, and do not add tests that
merely test internal implementation details.

We cannot control what tools contributors use, and we do not care or want to know about them. Do not mention bots or automated tooling in PRs, commits, or code, and do not submit generated slop or bloatware. Everything here needs to stay human, lean, and intentional. Low-effort automated submissions will be closed and blocked.

## Studio interface

Every change to the Studio interface follows the
[Studio design system](crates/studio/DESIGN_SYSTEM.md). The document maps
each component and each interaction pattern of Studio. It names the module
that owns each one.

- Reuse a listed component or pattern. Call its owner. Do not copy its
  code.
- A pull request that adds a component or a pattern that the document does
  not list adds it to the document, with the reason that no listed entry
  fits.
- A new component that duplicates a listed one is refused.

## Before opening a pull request

Run:

```sh
cargo fmt --all -- --check
bash .github/scripts/check-panic-unwind.sh
bash .github/scripts/check-engine.sh
bash .github/scripts/tests/release-notes.sh
bash .github/scripts/tests/release-security.sh
bash .github/scripts/tests/installer-security.sh
cargo clippy --workspace --all-targets --all-features -- -D warnings
cargo test --workspace --all-targets --all-features --exclude rustel-studio-e2e -- --test-threads=1
cargo test --release -p rustel-runtime --test e2e
cargo build -p rustel
cargo test -p rustel-studio-e2e --features pty -- --test-threads=1
```

On Windows, also run `.github/scripts/tests/installer-security.ps1` in
PowerShell. The release tests use a local repository and a CLI double to
check publication order and rejection handling. GitHub CLI owns cryptographic
verification. A release run verifies the real bundles before and after upload.

The last two commands build the product binary and run the studio's end-to-end
suite. Most tests open a real studio headlessly, type into it, and assert on
the screens it paints. The `pty` feature also checks that the product binary
starts, resizes and quits in a real terminal. The suite must run serially, so
it has a command of its own and the workspace test leaves it out.
A PR that changes the studio must keep this suite passing. CI runs it only in
the heavy tier (see "How CI runs, and why"). Run it locally, or ask a
maintainer to dispatch Heavy CI for the PR's current commit.

One test in the workspace run reports as ignored: the Link wire test, which
binds the shared multicast port on every interface. The macOS firewall asks a
desktop for its consent to that, again for every rebuilt binary, so the test
stays out of plain runs. CI runs it with `--ignored`. To run it yourself:

```sh
cargo test -p rustel-runtime --all-features --test link -- --ignored
```

Answer the firewall once for that binary.

The `--release` command above it evaluates, queries, and renders all committed
corpus scores. It takes about fifteen seconds with a warm sample cache. The
first run downloads the sample banks used by the scores and takes longer.

`--release` is required. The ordinary debug workspace test compiles the target
but skips its measurements because debug and optimised builds do not produce
the same results for a few scores.

The default product includes [Hydra visuals](docs/hydra.md). Procedural and
camera visuals need no separate system graphics library or network;
`initImage()` fetches the public HTTPS image named by the score. Shaders are
composed in Rust and rendered through wgpu, which can fall back to a
software rasteriser on a machine with no GPU.

On a machine with neither a GPU nor a software rasteriser, the renderer
suites skip their tests and pass.

The explicit `-p rustel --no-default-features --features mp3-export` binary
build has no graphics stack. CI checks that lean build, the complete default
build, and the all-features build. Cargo builds dev-dependencies for every
test target regardless of features. A single ungated `rustel-hydra` under
`[dev-dependencies]` would therefore add its whole dependency tree to a lean
test. Keep it an optional normal dependency, which integration tests can also
use. Gate the tests that use it on the feature, as `tests/semantic/hydra.rs`
does.

Csound integration tests use double-precision Csound 6.18 from the system.
Set `RUSTEL_CSOUND_LIBRARY` to its shared library to require these tests.
Without that variable, they skip only when Csound is absent. The Linux CI job
installs the library and requires the tests. A Csound change needs a local run
with the variable set, including the Studio export and runtime tests.

## Scripted studio checks

A PR can check its feature with a script that drives Studio through
[remote control](docs/studio.md#remote-control). The script sends keys and
reads the screen back as text. When it helps, run it after each change to make
sure nothing in Studio breaks. It can also catch bugs in the engine and the
rest of rustel, since Studio uses all of it.

Set `RUSTEL_CONFIG_DIR` to an empty scratch folder, so the check never
touches your own sets, settings or caches. Then start Studio with remote
control:

```sh
rustel studio song.strudel --remote-control --auth-token check-token
```

If another Studio may be running, as from another worktree, pass
`--remote-control=127.0.0.1:<port>` and connect to that port instead.

Studio needs a terminal to draw in. A script can start it in a pseudo-terminal
instead of a window, but it must keep reading what Studio writes there.
Otherwise the terminal's buffer fills, Studio waits for it to drain, and
commands get no reply.

Connect to `127.0.0.1:9247` with any TCP client, in any language. Send one
command per line: `auth <token>` once, then `key <chord>` or `screen`. Each
reply is one line: `ok`, `err <message>`, or `screen <json>` with the screen
text. A session that plays the score and reads the screen looks like this:

```text
> auth check-token
< ok
> key f5
< ok
> screen
< screen {"cols":160,"rows":48,"text":...}
```

For example, in Python:

```python
import socket, time

conn = socket.create_connection(("127.0.0.1", 9247)).makefile("rw")

def send(line):
    conn.write(line + "\n")
    conn.flush()
    return conn.readline()

send("auth check-token")
send("key f5")
time.sleep(1)
print(send("screen"))
```

Wait a moment after `key f5`, so the screen shows playback. Send `key f8` to
stop and `key ctrl-q` twice to quit. Compare the screen text with what you
expect.

## Where code lives

### The studio

`crates/studio/src/app.rs` holds the studio's `App`, what is needed to build
it, and `run`. The App's behaviour is split by feature under
`crates/studio/src/app/`. There is one file for each visible surface
(`mixer.rs`, `reference_panel.rs`, `settings_sheet.rs`, ...) and a few files
for the code that every feature uses (`keyboard.rs`, `mouse.rs`, `render.rs`,
`event_loop.rs`, ...). The module doc at the top of `app.rs` lists them.

Each of those files is an `impl App` block of its own. A method another file
calls is `pub(super)`, which keeps it inside the `app` module; everything else
is private to its file.

What each surface draws, and how it answers keys and the pointer, is in the
[Studio design system](crates/studio/DESIGN_SYSTEM.md). See
[Studio interface](#studio-interface).

To trace a behavior, start at `app/event_loop.rs`, which pumps background
work, dispatches terminal events and decides when to draw. Keys and pointer
events enter through `app/keyboard.rs` and `app/mouse.rs`, then reach the
feature file named in `app.rs`. An update goes through `app/evaluation.rs`
to `worker.rs`, which owns `engine.rs` on its own thread; the reply comes back
through `app/evaluation.rs`. `app/render.rs` builds the frame, while `view.rs`
and `view/layout.rs` decide what appears where.

```text
UI thread                                         engine worker thread

app/event_loop.rs
  |-- app/keyboard.rs, app/mouse.rs
  |     `-- feature file (see app.rs)
  |           `-- app/evaluation.rs -- update --> worker.rs
  |                                 <-- reply ---   `-- engine.rs
  `-- app/render.rs
        `-- view.rs, view/layout.rs
```

The end-to-end harness in `app/harness.rs` drives these same paths; its tests
are grouped by surface in `crates/studio-e2e/tests/`.

For a quick check while working on Studio internals, run the focused library
suite before the end-to-end suite:

```sh
cargo test -p rustel-studio --lib -- --test-threads=1
```

### Tests

Add tests only when they are genuinely necessary to verify observable behavior
or guard a real regression. Do not add tests that test internal implementation
details.

Unit tests live at the bottom of the file they test, in a `#[cfg(test)]`
module - the layout the Rust book teaches:

- A unit test uses `use super::*;` and may exercise private behavior
  directly. Keep it small and focused on the unit's logic. Group a large
  suite into named child modules inside the same inline block.
- A crate's own `tests/` folder is for integration tests. Those compile as a
  separate crate and see only the public API.
- Split large integration suites into topic files under `tests/<name>/`.
  Keep shared fixtures and process-wide locks in the suite's parent module.
- Do not extract unit tests into separate files (`#[path]` modules or
  `src/tests/` trees), and do not expose internals just to move a test into
  the integration suite.

### Reviewing a move

To review a change that moves code between files, dim the moved lines. The
other lines are the real changes:

```sh
git diff --color-moved=dimmed-zebra --color-moved-ws=allow-indentation-change
```

`git blame -C -C` follows a line's history across the move.

## Comments

Add comments only when genuinely necessary. Do not narrate what the code
already makes obvious.

A doc comment states the contract in the present tense: what the item
guarantees and under which conditions, usually in one to three sentences.
Describe Rustel directly. Leave implementation history, pull request
narration, chains of reproducers and capitals for emphasis out of every
comment. Keep a Strudel parity note to a short clause, and only where the
behaviour would otherwise look like a bug. Write cross-references as short
pointers, such as "Mirrors [`x`]".

## Reading a corpus failure

- `event count changed` prints the committed expectation and current count.
  `the N events changed` prints the expected and actual `haps_sha256`; the
  count is equal but at least one event's canonical value moved.
- `audio changed` prints the expected and actual `audio_sha256`, followed by
  the peak, RMS, and audible-frame measurements. Samples are hashed on a
  quantised grid, and peak, RMS and audible frames are compared with a small
  tolerance; the event stream, its hash, the span count, the duration and the
  frame count are compared exactly. Set `RUSTEL_E2E_EXACT=1` to gate on the
  audio hash as well - see "What the goldens prove".
- `could not load their samples` is a fetch/cache failure, not a sound
  difference. Run once with network access or point `RUSTEL_SAMPLE_CACHE` at a
  warm cache.
- `failed to run` identifies an evaluation, query, render, or non-finite-audio
  failure.
- `no committed expected result` means a new score needs review and adoption;
  `committed golden row(s) have no score` means a score was removed without
  removing or replacing its expectation.

In every comparison, **expected** means the committed `.jsonl` and **actual**
means what the current engine produced. The failure prints a copy-pasteable
`git diff --no-index` command for each changed set. That command exits with
status 1 when it successfully finds a difference; the status is not another
test failure.

The timing line is informational on ordinary machines. Only a stable machine
that recorded `golden/timing.json` should set `RUSTEL_E2E_SPEED_GATE=1`.

## Reviewing an intentional sound change

For every set that changes, the suite writes the new complete measurement next
to the committed golden:

```text
crates/runtime/tests/e2e/golden/corpus.jsonl.actual
crates/runtime/tests/e2e/golden/docs.jsonl.actual
crates/runtime/tests/e2e/golden/probes.jsonl.actual
```

Review the diff first. If it is the change you intended, replace the matching
golden and commit that diff. If it is surprising, keep the actual file locally
while debugging; it is ignored by Git.

For example, from the repository root:

```sh
git diff --no-index -- crates/runtime/tests/e2e/golden/corpus.jsonl crates/runtime/tests/e2e/golden/corpus.jsonl.actual
```

After reviewing an intentional change, adopt it on PowerShell with:

```powershell
Copy-Item -Force crates/runtime/tests/e2e/golden/corpus.jsonl.actual crates/runtime/tests/e2e/golden/corpus.jsonl
git diff -- crates/runtime/tests/e2e/golden/corpus.jsonl
```

Or in a POSIX shell:

```sh
cp crates/runtime/tests/e2e/golden/corpus.jsonl.actual crates/runtime/tests/e2e/golden/corpus.jsonl
git diff -- crates/runtime/tests/e2e/golden/corpus.jsonl
```

Each golden is JSON Lines, sorted by score, so the review shows one line for
each score that moved. A new hash proves that behaviour changed, not that the
new behaviour is correct. Explain why each score should move in the pull
request and add a focused regression score or test when that is practical.

## Adding a regression score

Add a focused `.strudel` file under
`crates/runtime/tests/e2e/scores/corpus/regressions/` with a provenance header:

```js
/*
  @by your name or handle
  @origin regressions
  @duration 4
*/
```

A score written in Mondo is a `.mondo` file. Mondo has no `/* */` comments,
so it writes the same fields as `//` lines. A SuperCollider score (`.scd`)
uses the same `//` lines:

```text
// @by your name or handle
// @origin regressions
// @duration 4
```

A score written in Tidal is a `.tidal` file. Tidal comments start with `--`,
so it writes the same fields as `--` lines:

```text
-- @by your name or handle
-- @origin regressions
-- @duration 4
```

Run the release suite. It reports the missing golden and writes the complete
candidate `corpus.jsonl.actual`; review and adopt it as above.

## What the goldens prove

The native suite compares the current engine with a committed capture of this
engine. It catches changes quickly and offline once samples are cached. It does
not prove browser parity by itself; maintainers use the separate comparison
with strudel.cc in the browser for that (Firefox is the reference).

Parity includes upstream behavior that may look odd. Crashes, hangs, and unsafe
resource use are exceptions: those are refused safely instead of copied.

Matching the capture's OS and architecture does not guarantee bit-identical
audio. glibc selects its libm implementations per CPU, so two x86_64 Linux
hosts can disagree in the last bits of `sin`, `exp` and `powf`. Quantisation
absorbs most of these differences, but some can still change the audio hash.

Set `RUSTEL_E2E_EXACT=1` on the machine capturing goldens to gate on
`audio_sha256`. Elsewhere, a changed hash triggers a comparison of peak, RMS
and audible frames against their tolerances. Differences below tolerance are
counted and printed. Every platform compares the event count, `haps_sha256`,
source-location span count, duration and frame count exactly.

## How CI runs, and why

The workflows use GitHub-hosted Linux, macOS and Windows runners. `.github/workflows/ci.yml` runs ordinary checks on every pull request and push to `main`. It checks formatting, Clippy, supported feature sets and the serial workspace tests, and runs the tests of the hand-written `unsafe` code under Miri. `.github/workflows/heavy.yml` runs the release-mode corpus in portable and automatic acceleration modes and the Studio end-to-end suite. Heavy CI runs on `main` after ordinary CI completes (to avoid contending for hosted `macos-15` runners), twice weekly for cache warming, and when a maintainer dispatches it for an exact pull request commit.

A pull request with only Markdown changes skips the build and test jobs, except changes to `SECURITY.md`, `docs/cli.md`, `docs/hardware.md` or `docs/studio.md`, which run the full checks. Configure the `main` ruleset to require `CI result`, as described in [release setup](docs/releasing.md#branch-and-tag-rules). This job passes when the build and test jobs pass or are skipped.

The CI workflows declare read-only repository tokens. Checkouts do not persist credentials, and the jobs do not receive repository secrets. No CI workflow uses a self-hosted runner.

Heavy CI calls `.github/workflows/heavy-checks.yml` from the same trusted revision for both targets. PR jobs have enforced `cache-mode: read` and restore caches without saving. Main jobs have `cache-mode: write` and can refresh caches. [Cache permissions](https://docs.github.com/en/actions/reference/workflows-and-actions/dependency-caching#controlling-cache-access-with-cache-mode) are separate from the repository token: checking out a PR during a dispatch from `main` does not give that job a PR-scoped cache. The read-only mode keeps PR code from writing caches later consumed by main jobs. The ordinary checks follow the same rule: jobs in `ci.yml` restore their caches on pull requests and save them only from pushes to `main`. A pull request's cache save is scoped to that pull request, so `main` can never reuse it. Each extra generation counts against the repository's 10 GB cache quota, and pull request saves pushed the heavy sample caches out of that quota. The warming runs then saved caches that later heavy runs could not find.

### Running heavy checks for a pull request

Review the proposed code and workflow changes, then record the current full head SHA:

```sh
gh pr view <number> --json headRefOid --jq .headRefOid
gh workflow run heavy.yml --ref main -f pr_number=<number> -f sha=<full-40-character-sha>
```

The Actions page offers the same operation: choose **Heavy CI → Run workflow**, select `main`, then enter the PR number and full SHA. The workflow definition comes from `main`. Its first job checks that the PR is open, targets this repository's `main`, and still has the requested SHA. Each test job checks the SHA again after checkout, before running PR code. The run summary records the SHA. A later push changes the PR head; dispatch a new heavy run for the new SHA. A prior run does not qualify the new commit.

Maintainers should dispatch heavy CI for changes to the engine, scheduler, audio rendering, corpus goldens, Studio behavior or any other release-critical path. The ordinary checks run regardless of this choice. The heavy jobs are optional PR checks, so do not make them unconditional required status checks.

### Unsafe code and Miri

[Miri](https://github.com/rust-lang/miri) interprets Rust code and stops on undefined behavior: a read outside a buffer, a freed pointer, uninitialized memory, a data race or a leak. `.github/scripts/miri.sh` runs the tests of the hand-written `unsafe` code under Miri: the audio rings, the unchecked sample reads, the AVX2 kernels, the tagged location pointers, the callback host pointers, the QuickJS allocator and the bridge frame stack.

```sh
bash .github/scripts/miri.sh
```

The script installs the nightly toolchain named at its top. Miri does not run C code or inline assembly, so a test with QuickJS, an audio device or an OS call stays out of the list. When you add `unsafe` code, write a test with no such call and add the module to the script. Miri is 50 to 300 times slower than a native run, so keep the test small. `cfg!(miri)` cuts a loop count for the Miri run only.

### Build and test behavior

Native build profiles must use `panic = "unwind"` so score panic boundaries
can report failures and rebuild the affected session. The release panic check
asks Cargo for the effective strategy, including configuration, environment,
and Rust flags. Do not override it with `panic = "abort"`. Recovery does not
cover aborts, process crashes, or panics in the real-time audio callback.

In the CI workflows, all `run` steps use Bash, except two steps that run only on Windows and set `shell: powershell`. The first one is the first shell step of the job. It puts Git Bash on `PATH` before a Bash step executes; otherwise the runner can select WSL's `bash.exe`, which cannot read the Windows job script path. The second one checks that the MSVC linker works before the first build. Linux jobs install ALSA, libudev and, where needed, Mesa's software Vulkan driver. The ordinary Linux job frees disk before linking its larger debug test binaries.

The ordinary check builds the default and lean product feature sets, the Studio-without-Hydra combination, standalone engine consumers, and selected WebAssembly and Apple silicon profiles. The corpus runs an optimized build twice so a difference between portable and automatically selected audio kernels is visible. Golden audio hashes may differ in their last bits across hosts; see the corpus suite guide above for the exact/tolerant comparison rules.

Sample downloads use per-platform hosted caches. The loader rechecks cached files against pinned hashes. Twice-weekly heavy runs keep corpus and Studio entries warm; a cold cache can otherwise cause simultaneous CDN fetches. `RUSTEL_SAMPLE_CACHE` is set per step because the `runner` context is unavailable in job-level `env`. `TMPDIR` is isolated per run attempt. Failing corpus and Studio goldens are uploaded as short-lived artifacts.

Concurrency is per job and platform. A newer run cancels the older run for the same ref, including `main`. Heavy PR dispatches use the PR number as their concurrency key, so a newer dispatch supersedes an older one for that PR. A heavy PR run is valid only for the SHA recorded in its summary.

## Performance checks

`rustel-bench` measures every seam of a score: session start, first and
later evaluations, an edit, the first query, steady queries and
one-eighth-cycle playback windows. For each seam it records wall time,
process CPU time, allocations, the bytes the seam keeps and its peak.

```sh
cargo build --release -p rustel-bench
target/release/rustel-bench run --out base.json
# change the engine, rebuild, then:
target/release/rustel-bench run --out new.json
target/release/rustel-bench compare base.json new.json
```

With no path, `run` measures `crates/runtime/examples/songs`. Name scores or
folders to measure others, and add `--quick` for one round per score.
`compare` exits with status 1 when a seam got worse past its tolerance or a
score stopped evaluating. Allocation counts and kept bytes do not depend on
machine load, so they gate within a few percent. Time gates at 25%: compare
two runs made on one machine in one session.

## Public evidence privacy

Do not commit details that identify a contributor's workstation: ownership,
usernames, home-directory paths, hostnames, serial or device identifiers, or
exact personal-workstation specifications. Public benchmark evidence should
use an anonymous hardware class and sanitized paths; retain detailed machine
fingerprints only in private working data.

## Licence

Contributions are AGPL-3.0-or-later, like the rest of the project. See
[LICENSE](LICENSE) and [NOTICE.md](NOTICE.md).
