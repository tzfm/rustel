use super::*;

#[test]
fn continuous_arithmetic_query_keeps_wholeless_haps_across_cycles() {
    for source in ["s(rand.mul(3))", "s(rand.range(0, 4))", "s(irand(3))"] {
        let runtime = semantic_runtime(source);
        for cycles in [1, 2, 3] {
            let haps = query_active(&runtime, Fraction::ZERO, Fraction::int(cycles))
                .expect("query continuous signal");
            assert_eq!(haps.len(), cycles as usize, "{source} over {cycles} cycles");
            assert!(haps.iter().all(|hap| hap.whole().is_none()));
        }
    }

    let runtime = semantic_runtime("s(rand.mul(3))");
    let haps = runtime
        .query_with_controls(
            Slot::Active,
            0,
            Fraction::ZERO,
            Fraction::int(2),
            &[("_cps", 0.5)],
        )
        .expect("scheduler query continuous signal");
    assert_eq!(haps.len(), 2);
    assert!(haps.iter().all(|hap| hap.whole().is_none()));

    let explicitly_sorted = semantic_runtime("s(rand.mul(3)).sortHapsByPart()");
    assert!(
        query_active(&explicitly_sorted, Fraction::ZERO, Fraction::int(2))
            .expect("explicit comparator throw is caught")
            .is_empty()
    );
    assert!(explicitly_sorted.take_query_throw().is_some());
}

#[test]
fn controls_query_accepts_the_native_active_wrapper() {
    let runtime = semantic_runtime(r#"s("bd")"#);
    let haps = runtime
        .query_with_controls(
            Slot::Active,
            0,
            Fraction::ZERO,
            Fraction::ONE,
            &[("_cps", 0.5)],
        )
        .expect("query native active Pattern with scheduler controls");
    assert_eq!(haps.len(), 1);
    assert_eq!(haps[0].value.get("s").and_then(Value::as_str), Some("bd"));
}

/// The free form of a list control stands for the list it was given.
#[test]
fn a_list_control_takes_the_value_of_its_free_form() {
    let partials = |source: &str| {
        let runtime = semantic_runtime(source);
        let haps = query_active(&runtime, Fraction::ZERO, Fraction::ONE).expect("query");
        haps[0].value.get("partials").cloned()
    };
    let list = partials("s('saw').partials([1, 0.5])");
    assert!(list.is_some());
    assert_eq!(partials("s('saw').partials(partials([1, 0.5]))"), list);
}

/// An event that JavaScript made keeps its controls in the calls after it.
#[test]
fn an_event_from_javascript_keeps_its_controls() {
    let tagged = "note(60).s('x').group(1).fmap(v => ({ ...v, tag: 1 }))";
    for call in [
        "csound('a')",
        "csoundm('a')",
        "scsynth('a')",
        "sdbus(0, 'lpf', 400)",
        "groupmod(lpf(400))",
    ] {
        let runtime = semantic_runtime(&format!("{tagged}.{call}"));
        for hap in query_active(&runtime, Fraction::ZERO, Fraction::ONE).expect("query") {
            assert!(hap.value.get("group").is_some(), "{call}: {:?}", hap.value);
        }
    }
}
