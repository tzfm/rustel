//! REPL lane bookkeeping remains host-owned after rejected score mutations.

use rustel_fraction::Fraction;
use rustel_jsruntime::{JsRuntime, Slot};
use rustel_transpiler::TranspileOptions;

fn runtime() -> JsRuntime {
    let runtime = JsRuntime::new().expect("runtime");
    runtime
        .install_semantic_bindings()
        .expect("semantic bindings");
    runtime
}

#[test]
fn rejected_intrinsic_mutation_does_not_poison_the_next_lane_save() {
    let runtime = runtime();
    let rejected = runtime
        .evaluate_score(
            r#"
              Object.entries = () => { throw new Error('poisoned Object.entries'); };
              String.prototype.startsWith = () => { throw new Error('poisoned startsWith'); };
              String.prototype.endsWith = () => { throw new Error('poisoned endsWith'); };
              String.prototype.includes = () => { throw new Error('poisoned includes'); };
              throw new Error('reject after intrinsic mutation');
              pure('unreachable')
            "#,
            &TranspileOptions::default(),
        )
        .expect_err("the first save deliberately rejects after mutating intrinsics");
    assert!(
        rejected.contains("reject after intrinsic mutation"),
        "wrong first-save error: {rejected}"
    );

    runtime
        .evaluate_score(
            "pure('recovered').p('Srecovered')",
            &TranspileOptions::default(),
        )
        .expect("private lane finalization must recover on the next save");
    let haps = runtime
        .query(Slot::Active, 0, Fraction::ZERO, Fraction::ONE)
        .expect("query recovered score");
    assert_eq!(haps.len(), 1);
    assert!(haps[0].show().contains("recovered"), "{}", haps[0].show());
}

/// Pins the REPL's `hush()`: it returns silence that still takes pattern
/// methods, and drops the lanes, the muted lanes and the `all` and `each`
/// transforms collected before it while lanes collected after it play.
#[test]
fn hush_clears_the_lanes_before_it_and_keeps_the_ones_after() {
    let runtime = runtime();
    let query = |source: &str| {
        runtime
            .evaluate_score(source, &TranspileOptions::default())
            .expect("evaluate");
        runtime
            .query(Slot::Active, 0, Fraction::ZERO, Fraction::ONE)
            .expect("query")
    };

    let haps = query("hush().color('white')");
    assert!(haps.is_empty(), "hush() is not silent: {haps:?}");

    let haps = query(
        r#"
          all(x => x.fast(2));
          each(x => x.fast(3));
          pure('gone').p('gone');
          hush();
          pure('after').p('after');
        "#,
    );
    assert_eq!(haps.len(), 1, "{haps:?}");
    assert!(haps[0].show().contains("after"), "{}", haps[0].show());

    // A muted lane before hush() is not in the shadow of the score.
    query(
        r#"
          s("bd").vst("fx").p('_gone');
          hush();
          s("hh").vst("fx").p('_kept');
        "#,
    );
    let stopped = std::sync::atomic::AtomicBool::new(false);
    let budget = std::time::Duration::from_secs(1);
    let cap = rustel_core::DEFAULT_HAP_BUDGET;
    let shadow = runtime
        .query_shadow(Fraction::ZERO, Fraction::ONE, budget, cap, &stopped)
        .expect("shadow");
    assert_eq!(shadow.len(), 1, "{shadow:?}");
    assert!(shadow[0].show().contains("hh"), "{}", shadow[0].show());
}

#[test]
fn each_transforms_each_lane_before_all_and_resets_across_evaluations() {
    let runtime = runtime();
    let query = |source: &str| {
        runtime
            .evaluate_score(source, &TranspileOptions::default())
            .expect("evaluate");
        runtime
            .query(Slot::Active, 0, Fraction::ZERO, Fraction::ONE)
            .expect("query")
    };

    // `each` returns silence that still accepts pattern methods.
    let haps = query("each(x => x).color('white')");
    assert!(haps.is_empty(), "each() is not silent: {haps:?}");

    // `each` doubles both running lanes.
    let haps = query(
        r#"
          $: pure('a');
          $: pure('b');
          each(x => x.fast(2));
        "#,
    );
    let a_count = haps.iter().filter(|h| h.show().contains("a")).count();
    let b_count = haps.iter().filter(|h| h.show().contains("b")).count();
    assert_eq!((a_count, b_count), (2, 2), "{haps:?}");

    // `each` changes every lane with a control transform.
    let haps = query(
        r#"
          $: s('bd');
          $: s('hh');
          each(x => x.gain(0.5));
        "#,
    );
    assert_eq!(haps.len(), 2, "{haps:?}");
    for hap in &haps {
        assert_eq!(
            hap.value.get("gain"),
            Some(&rustel_core::Value::F64(0.5)),
            "{hap:?}"
        );
    }

    // `each` calls the transform once per lane with a single argument before
    // stacking, so lane-dependent transforms observe each lane separately.
    let haps = query(
        r#"
          let calls = 0;
          each(function (pat) {
            if (arguments.length !== 1) throw new Error('expected 1 arg');
            calls += 1;
            return pat.gain(calls * 0.25);
          });
          $: s('bd');
          $: s('hh');
        "#,
    );
    assert_eq!(haps.len(), 2, "{haps:?}");
    let gains: Vec<_> = haps.iter().map(|h| h.value.get("gain")).collect();
    assert_eq!(
        gains,
        vec![
            Some(&rustel_core::Value::F64(0.25)),
            Some(&rustel_core::Value::F64(0.5)),
        ],
        "{haps:?}"
    );

    // A later `each` replaces an earlier one (single slot).
    let haps = query(
        r#"
          each(x => x.fast(5));
          each(x => x.fast(2));
          $: pure('a');
        "#,
    );
    assert_eq!(haps.len(), 2, "{haps:?}");

    // `each` runs on each lane before stacking, then `all` runs once on the stack.
    let _ = runtime.take_logs();
    let haps = query(
        r#"
          each(x => { console.log('each'); return x.fast(2); });
          all(x => { console.log('all'); return x.gain(0.5); });
          $: s('bd');
          $: s('hh');
        "#,
    );
    assert_eq!(runtime.take_logs(), ["each", "each", "all"]);
    assert_eq!(haps.len(), 4, "{haps:?}");
    for hap in &haps {
        assert_eq!(
            hap.value.get("gain"),
            Some(&rustel_core::Value::F64(0.5)),
            "{hap:?}"
        );
    }

    // Without labeled lanes, `each` applies to the returned pattern.
    let haps = query(
        r#"
          each(x => x.fast(2));
          pure('solo');
        "#,
    );
    assert_eq!(haps.len(), 2, "{haps:?}");
    assert!(haps.iter().all(|h| h.show().contains("solo")), "{haps:?}");

    // The next evaluation resets `each`.
    let haps = query("$: pure('plain');");
    assert_eq!(haps.len(), 1, "{haps:?}");
}

#[test]
fn each_rejects_non_function_and_undefined_results() {
    let runtime = runtime();

    let non_fn = runtime
        .evaluate_score("$: pure('a'); each(42);", &TranspileOptions::default())
        .expect_err("non-function each must raise TypeError");
    assert!(
        non_fn.contains("TypeError") && non_fn.contains("each transform is not a function"),
        "{non_fn}"
    );

    let undef_lane = runtime
        .evaluate_score("$: pure('a'); each(x => {});", &TranspileOptions::default())
        .expect_err("undefined each result on lane must raise TypeError");
    assert!(
        undef_lane.contains("TypeError")
            && undef_lane.contains("each transform returned undefined"),
        "{undef_lane}"
    );

    let undef_returned = runtime
        .evaluate_score("each(x => {}); pure('a');", &TranspileOptions::default())
        .expect_err("undefined each result on returned pattern must raise TypeError");
    assert!(
        undef_returned.contains("TypeError")
            && undef_returned.contains("each transform returned undefined"),
        "{undef_returned}"
    );
}

/// `.p(name)` under a label names the lane of the label. It makes no second
/// lane that plays the pattern again.
#[test]
fn a_pattern_named_under_a_label_is_one_lane() {
    let runtime = runtime();
    for (source, expected) in [
        ("$: s('bd').p('x')", &["bd"][..]),
        ("drums: s('bd').p('x').p('y')", &["bd"]),
        ("$: s('hh');\n$: tidal('d1 $ s \"bd\"')", &["bd", "hh"]),
        ("$: tidal('d1 $ s \"bd\"\\nd2 $ s \"hh\"')", &["bd", "hh"]),
        ("$: s('bd').p('x');\n$: s('hh').p('x')", &["bd", "hh"]),
        // The label mutes the lane, or plays it solo.
        ("_$: s('bd').p('x');\n$: s('hh')", &["hh"]),
        ("$: s('bd').p('x').q();\n$: s('hh')", &["hh"]),
        ("S$: s('bd').p('x');\n$: s('hh')", &["bd"]),
        // Two labels are two lanes, and so are two names.
        ("const drums = s('bd');\n$: drums;\n$: drums", &["bd", "bd"]),
        ("s('bd').p('x').p('y')", &["bd", "bd"]),
    ] {
        runtime
            .evaluate_score(source, &TranspileOptions::default())
            .expect(source);
        let haps = runtime
            .query(Slot::Active, 0, Fraction::ZERO, Fraction::ONE)
            .expect(source);
        let mut sounds: Vec<&str> = haps
            .iter()
            .filter_map(|hap| hap.value.get("s")?.as_str())
            .collect();
        sounds.sort_unstable();
        assert_eq!(sounds, expected, "{source}");
    }
}
