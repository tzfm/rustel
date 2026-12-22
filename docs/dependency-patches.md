# Dependency patches

- [Crossterm](https://github.com/tzfm/crossterm/commit/477adaf7609d68db3e02156d1207bb64913caad9) keeps the text a key produces in kitty and reads keys that arrive [during a terminal resize](https://github.com/crossterm-rs/crossterm/pull/1128).
  Upstream now handles [alternate key codes](https://github.com/crossterm-rs/crossterm/pull/1235) and [F15 to F20](https://github.com/crossterm-rs/crossterm/pull/1234).
  Return to crates.io when a release includes both the text and resize fixes.
- **rquickjs 0.14:** pinned to [tzfm/rquickjs](https://github.com/tzfm/rquickjs/commit/3d009e0fe45e99ac7d2137b42292561e0c750ef6) so cancellation can discard queued JavaScript jobs without executing them.
  Its QuickJS submodule pins [tzfm/quickjs](https://github.com/tzfm/quickjs/commit/e680b12215bc3be0e5128c320f4b369f59b13562).
  This revision preserves new jobs that finalizers queue while old jobs are discarded.
  It also stops long array methods at the script limit ([QuickJS-NG #1756](https://github.com/quickjs-ng/quickjs/pull/1756), [#1857](https://github.com/quickjs-ng/quickjs/pull/1857)), and a stop inside `find` no longer crashes ([#1826](https://github.com/quickjs-ng/quickjs/pull/1826)).
  The stops inside iterator `drop`, `Math.sumPrecise` and three `Set` methods have no upstream pull request yet.
  Replace the pin when a compatible official rquickjs release includes the cancellation API and these fixes.
  The API proposals are [QuickJS-NG #1745](https://github.com/quickjs-ng/quickjs/pull/1745) and [rquickjs #763](https://github.com/DelSkayn/rquickjs/pull/763).
- **pulseaudio 0.3.2:** pinned to [the commit of PR #22](https://github.com/colinmarc/pulseaudio-rs/commit/49f1f69a6b500bb513164edc2c19c69446f53a8c) in colinmarc/pulseaudio-rs because the connection reactor's read loop grows its buffer by a zeroed megabyte on every socket wakeup, which costs more than the audio each wakeup carries on a small machine.
  The commit reads into a scratch it keeps between wakeups instead. Nothing else in the crate is changed.
  Replace the pin when an official release includes [PR #22](https://github.com/colinmarc/pulseaudio-rs/pull/22).
