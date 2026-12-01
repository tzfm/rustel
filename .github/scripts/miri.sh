#!/usr/bin/env bash
set -euo pipefail

# Runs the tests of the hand-written unsafe code under Miri. Miri interprets
# the code and stops on undefined behavior: a read outside a buffer, a freed
# pointer, uninitialized memory, a data race or a leak.
#
# Miri does not run C code or inline assembly. A test with QuickJS, an audio
# device or an OS call stays out of this list. When you add unsafe code, add
# the module of its tests here.

# Miri needs a nightly toolchain. The date is fixed so a new nightly does not
# break a pull request. Move the date by hand.
toolchain="${MIRI_TOOLCHAIN:-nightly-2026-10-07}"
rustup toolchain install "$toolchain" --profile minimal --no-self-update \
  --component miri --component rust-src

# The tests compare float bits. Without this flag, Miri changes the sign of a
# NaN and the last digit of some math functions on purpose.
export MIRIFLAGS="-Zmiri-deterministic-floats"

# A filter with no match passes with zero tests, so refuse an empty run.
log=$(mktemp)
trap 'rm -f "$log"' EXIT
miri() {
  cargo "+$toolchain" miri test "$@" 2>&1 | tee "$log"
  if grep -q '^running 0 tests' "$log"; then
    echo "error: a filter matches no test: cargo miri test $*" >&2
    exit 1
  fi
}

# Callback host, metrics, cancel pointers, tagged location pointers, and
# dyadic spare-capacity fill. The byte copies of table entries, the meetings
# made in those copies, and the sort that moves each hap once.
miri -p rustel-core --lib -- callback_query_metrics_tests value::tests \
  table::tests::bitwise_copies table::tests::meetings_made_in_byte_copies \
  stable_sort_tests locations::tests fused::tests
miri -p rustel-core --test js_query_refusal --test stack_failure_isolation \
  --test review_remediations

# Event ring, asset ring, input ring and unchecked sample reads.
miri -p rustel-audio --lib -- ring:: assets:: input:: \
  sample::interpolation_tests sample::reversed_tests
miri -p rustel-audio --test ring_roles --test no_alloc_callback -- \
  released_roles tripwire ring_callback_path

# The producer and the consumer on two threads, under 16 thread schedules.
MIRIFLAGS="$MIRIFLAGS -Zmiri-many-seeds=0..16" \
  miri -p rustel-audio --lib -- observed_depth_stays_bounded ownership_tests \
    baton_crosses_threads snapshots_share_published_slots_safely_with_the_producer \
    retirement_excludes_publication

# Csound command and sample transfers between the callback and its worker.
MIRIFLAGS="$MIRIFLAGS -Zmiri-many-seeds=0..16" \
  miri -p rustel-csound --lib -- worker::tests

# Plugin jobs between the callback and its workers: the post, the claim,
# the park and the join, under 16 thread schedules. The park test leaves
# each job to a worker, so a worker that misses a post fails it.
MIRIFLAGS="$MIRIFLAGS -Zmiri-many-seeds=0..16" \
  miri -p rustel-audio --lib -- \
    pool::tests::each_posted_job_runs_once_when_the_callback_and_the_workers_race \
    pool::tests::a_worker_that_parks_never_misses_a_post

# PipeWire MIDI, which only Linux compiles: the state that callbacks reach
# through raw pointers, the registry and buffer parsing, and the output queue
# between its producer and consumer threads, under 16 thread schedules.
if [[ "$(uname -s)" == Linux ]]; then
  miri -p rustel-midi --lib -- pipewire::state::tests \
    pipewire::registry::tests pipewire::pod::tests pipewire::cycle::tests \
    pipewire::ring::tests
  MIRIFLAGS="$MIRIFLAGS -Zmiri-many-seeds=0..16" \
    miri -p rustel-midi --lib -- \
      pipewire::ring::tests::a_producer_and_a_consumer_on_two_threads_keep_every_message_whole
fi

# AVX2 kernels. Miri reports only the CPU features of the build, so this build
# turns AVX2 on.
RUSTFLAGS="-C target-feature=+avx2" miri -p rustel-audio --lib -- _kernel:: \
  distortion::tests::block_distortion_matches_per_sample_apply_bit_for_bit

# The plugin main-thread step queue. The queue and its panic transfer are
# plain Rust; the macOS run-loop calls behind it are FFI and stay outside
# Miri.
miri -p rustel-vst3 --lib -- main_thread::tests com::tests

# The AV1 picture decoder's unsafe calls into rav1d stay out. rav1d finds its
# default picture allocator by comparing function pointers, and Miri gives
# each use of a function its own address on purpose, so a decode under Miri
# stops inside rav1d before it reaches this code.

# QuickJS allocator and bridge frame stack.
miri -p rustel-jsruntime --lib -- alloc:: bridge:: runtime::inspection::
