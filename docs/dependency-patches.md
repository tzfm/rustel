# Dependency patches

- [Crossterm](https://github.com/tzfm/crossterm/commit/477adaf7609d68db3e02156d1207bb64913caad9) keeps the text a key produces in kitty and reads keys that arrive [during a terminal resize](https://github.com/crossterm-rs/crossterm/pull/1128).
  Upstream now handles [alternate key codes](https://github.com/crossterm-rs/crossterm/pull/1235) and [F15 to F20](https://github.com/crossterm-rs/crossterm/pull/1234).
  Return to crates.io when a release includes both the text and resize fixes.
- **rquickjs 0.14:** pinned to [tzfm/rquickjs](https://github.com/tzfm/rquickjs/commit/ed2337c6f187996ef97f7e4e44458cfbc33266f4) so cancellation can discard queued JavaScript jobs without executing them.
  Its QuickJS submodule pins [tzfm/quickjs](https://github.com/tzfm/quickjs/commit/9d69e9274835604995d05682796ff96db4c29a47).
  This revision preserves new jobs that finalizers queue while old jobs are discarded.
  Replace the pin when a compatible official rquickjs release includes the cancellation API and this finalizer fix.
  The API proposals are [QuickJS-NG #1745](https://github.com/quickjs-ng/quickjs/pull/1745) and [rquickjs #763](https://github.com/DelSkayn/rquickjs/pull/763).
- **pulseaudio 0.3.2:** pinned to [the commit of PR #22](https://github.com/colinmarc/pulseaudio-rs/commit/49f1f69a6b500bb513164edc2c19c69446f53a8c) in colinmarc/pulseaudio-rs because the connection reactor's read loop grows its buffer by a zeroed megabyte on every socket wakeup, which costs more than the audio each wakeup carries on a small machine.
  The commit reads into a scratch it keeps between wakeups instead. Nothing else in the crate is changed.
  Replace the pin when an official release includes [PR #22](https://github.com/colinmarc/pulseaudio-rs/pull/22).
