use super::*;

#[test]
fn raw_shrink_is_eager_host_free_but_retains_js_owned_helper_results() {
    let eager = semantic_runtime(
        r#"(() => {
             globalThis.rawPatternAmountHits = 0;
             globalThis.rawPatternAmountMismatch = 0;
             globalThis.rawPatternLateHits = 0;
             const amount = sequence(1, 2);
             const source = sequence('a', 'b', 'c', 'd');
             source.shrinklist = function (received) {
               globalThis.rawPatternAmountHits++;
               if (this !== source || received !== amount) {
                 globalThis.rawPatternAmountMismatch++;
               }
               return [pure('raw-eager').setSteps(2)];
             };
             const result = source._shrink(amount);
             source.shrinklist = function () {
               globalThis.rawPatternLateHits++;
               return [pure('late').setSteps(9)];
             };
             return result;
           })()"#,
    );
    assert!(
        !eager.active_needs_host(),
        "a custom raw helper returning a native graph must not become PatternOfJs"
    );
    assert_eq!(eager.get_number("rawPatternAmountHits"), Some(1.0));
    assert_eq!(eager.get_number("rawPatternAmountMismatch"), Some(0.0));
    let values = query_active(&eager, Fraction::ZERO, Fraction::ONE)
        .unwrap()
        .into_iter()
        .map(|hap| hap.value.show())
        .collect::<Vec<_>>();
    assert!(values.iter().any(|value| value == "raw-eager"));
    assert_eq!(
        eager.get_number("rawPatternLateHits"),
        Some(0.0),
        "raw shrink unexpectedly retained dynamic helper dispatch"
    );
    assert_clean(&eager, "raw eager purity");
    eager.clear_active();

    let owned = semantic_runtime(
        r#"(() => {
             let marker = { marker: 'raw-owned-helper-result' };
             globalThis.rawOwnedResultRef = new WeakRef(marker);
             let amount = sequence(1, 2);
             let source = sequence('a', 'b', 'c', 'd');
             source.shrinklist = function (received) {
               if (received !== amount) throw new Error('raw amount identity');
               return [pure(marker).setSteps(2)];
             };
             const result = source._shrink(amount);
             marker = null;
             amount = null;
             source = null;
             return result;
           })()"#,
    );
    assert!(
        owned.active_needs_host(),
        "a raw helper result containing a JS-owned value lost its sidecar"
    );
    owned.run_gc();
    owned.run_gc();
    owned.run_gc();
    owned
        .eval(
            r#"globalThis.rawOwnedResultAlive = Number(
                 rawOwnedResultRef.deref()?.marker === 'raw-owned-helper-result'
               )"#,
        )
        .unwrap();
    assert_eq!(owned.get_number("rawOwnedResultAlive"), Some(1.0));
    let values = query_active(&owned, Fraction::ZERO, Fraction::ONE)
        .unwrap()
        .into_iter()
        .map(|hap| hap.value.show())
        .collect::<Vec<_>>();
    assert!(
        values
            .iter()
            .any(|value| value.contains("raw-owned-helper-result")),
        "raw shrink lost its helper result's JS-owned value: {values:?}"
    );
    assert_clean(&owned, "raw helper ownership");
    owned.clear_active();
}

#[test]
fn raw_shrink_grow_share_the_canonical_stepwise_pool_and_recover_atomically() {
    let limit = rustel_core::MAX_STEPWISE_ENTRIES;

    for raw in ["_shrink", "_grow"] {
        rustel_core::reset_stepwise_entries_materialised();
        let exact = semantic_runtime(&format!("gap({limit}).{raw}(0)"));
        assert_eq!(
            rustel_core::stepwise_entries_materialised(),
            limit,
            "{raw} double-charged its exact default-helper handoff"
        );
        assert!(
            !exact.active_needs_host(),
            "{raw} scalar default unexpectedly retained JavaScript"
        );
        query_active(&exact, Fraction::ZERO, Fraction::ZERO).unwrap();
        assert_clean(&exact, &format!("{raw} exact boundary"));
        exact.clear_active();

        rustel_core::reset_stepwise_entries_materialised();
        let over = semantic_runtime(&format!("gap({}).{raw}(0)", limit + 1));
        assert_eq!(
            rustel_core::stepwise_entries_materialised(),
            0,
            "{raw} materialised after its +1 refusal"
        );
        assert!(matches!(
            query_active(&over, Fraction::ZERO, Fraction::ONE),
            Err(QueryError::Limit(QueryLimit::StepwiseExpansion {
                operation: "shrink/grow",
                minimum_entries,
                limit: actual,
            })) if minimum_entries == limit + 1 && actual == limit
        ));
        assert_clean(&over, &format!("{raw} +1 refusal"));
        over.evaluate_score("pure('recovered')", &TranspileOptions::default())
            .unwrap_or_else(|error| panic!("{raw} heap did not recover: {error}"));
        assert_eq!(
            query_active(&over, Fraction::ZERO, Fraction::ONE).unwrap()[0]
                .value
                .show(),
            "recovered"
        );
        assert_clean(&over, &format!("{raw} +1 recovery"));
        over.clear_active();
    }

    // A raw grow override is charged before any observable reverse, reduce,
    // spread iteration, or string reification. This is the same bounded
    // safety-phase divergence as the canonical public body.
    rustel_core::reset_stepwise_entries_materialised();
    let override_over = semantic_runtime(&format!(
        r#"(() => {{
             globalThis.rawGrowHelperHits = 0;
             globalThis.rawGrowReverseHits = 0;
             globalThis.rawGrowReduceHits = 0;
             globalThis.rawGrowIteratorHits = 0;
             globalThis.rawGrowParserHits = 0;
             setStringParser(value => {{
               globalThis.rawGrowParserHits++;
               return pure(value);
             }});
             const source = gap(1);
             const returned = Array({}).fill('raw');
             returned.reverse = function () {{
               globalThis.rawGrowReverseHits++;
               return this;
             }};
             returned.reduce = function () {{
               globalThis.rawGrowReduceHits++;
               return 0;
             }};
             returned[Symbol.iterator] = function () {{
               globalThis.rawGrowIteratorHits++;
               return Array.prototype[Symbol.iterator].call(this);
             }};
             source.shrinklist = function () {{
               globalThis.rawGrowHelperHits++;
               return returned;
             }};
             return source._grow(1);
           }})()"#,
        limit + 1
    ));
    assert_eq!(override_over.get_number("rawGrowHelperHits"), Some(1.0));
    for counter in [
        "rawGrowReverseHits",
        "rawGrowReduceHits",
        "rawGrowIteratorHits",
        "rawGrowParserHits",
    ] {
        assert_eq!(
            override_over.get_number(counter),
            Some(0.0),
            "raw grow crossed its preflight at {counter}"
        );
    }
    assert_eq!(rustel_core::stepwise_entries_materialised(), 0);
    assert!(matches!(
        query_active(&override_over, Fraction::ZERO, Fraction::ONE),
        Err(QueryError::Limit(QueryLimit::StepwiseExpansion {
            operation: "shrink/grow",
            minimum_entries,
            limit: actual,
        })) if minimum_entries == limit + 1 && actual == limit
    ));
    assert_clean(&override_over, "raw grow override refusal");
    override_over.clear_active();

    let exact_shared = semantic_runtime(
        r#"fastcat(pure(0), pure(1)).polyBind(value =>
             value === 0
               ? gap(8192)._shrink(0)
               : gap(8192)._grow(0)
           )"#,
    );
    rustel_core::reset_stepwise_entries_materialised();
    query_active(&exact_shared, Fraction::ZERO, Fraction::ONE).unwrap();
    assert_eq!(
        rustel_core::stepwise_entries_materialised(),
        16_384,
        "raw shrink/grow did not consume one shared query allowance"
    );
    assert_clean(&exact_shared, "raw exact shared pool");
    exact_shared.clear_active();

    let refused_shared = semantic_runtime(
        r#"fastcat(pure(0), pure(1)).polyBind(value =>
             value === 0
               ? gap(8000)._shrink(0)
               : gap(8385)._grow(0)
           )"#,
    );
    rustel_core::reset_stepwise_entries_materialised();
    assert!(matches!(
        query_active(&refused_shared, Fraction::ZERO, Fraction::ONE),
        Err(QueryError::Limit(QueryLimit::StepwiseExpansion {
            operation: "shrink/grow",
            minimum_entries: 16_385,
            limit: 16_384,
        }))
    ));
    assert_eq!(
        rustel_core::stepwise_entries_materialised(),
        8_000,
        "the refused raw branch materialised or used a separate pool"
    );
    assert_clean(&refused_shared, "raw shared-pool refusal");

    rustel_core::reset_stepwise_entries_materialised();
    query_active(&refused_shared, Fraction::ZERO, Fraction::new(1, 2)).unwrap();
    assert_eq!(rustel_core::stepwise_entries_materialised(), 8_000);
    assert_clean(&refused_shared, "raw shared-pool recovery");
    refused_shared.clear_active();
}

#[test]
fn patterned_shrink_keeps_receiver_override_and_owned_values_for_late_queries() {
    let runtime = semantic_runtime(
        r#"(() => {
             const source = sequence('a', 'b', 'c', 'd');
             const kept = { marker: 'owned-shrinklist' };
             globalThis.patternedShrinkKept = new WeakRef(kept);
             globalThis.patternedShrinkConstructionHits = 0;
             globalThis.patternedShrinkQueryHits = 0;
             globalThis.patternedShrinkThisMismatch = 0;
             source.shrinklist = function (amount) {
               globalThis.patternedShrinkConstructionHits++;
               if (this !== source) globalThis.patternedShrinkThisMismatch++;
               return [pure(`initial-${amount}`).setSteps(2)];
             };
             const result = source.shrink(sequence(1, 2));
             globalThis.patternedShrinkConstructionSteps = result._steps.show();
             source.shrinklist = function (amount) {
               globalThis.patternedShrinkQueryHits++;
               if (this !== source) globalThis.patternedShrinkThisMismatch++;
               return [pure(`${kept.marker}-${amount}`).setSteps(5)];
             };
             return result;
           })()"#,
    );
    assert!(
        runtime.active_needs_host(),
        "patterned shrink must retain its query-time JavaScript dispatch"
    );
    assert_eq!(
        runtime.get_number("patternedShrinkConstructionHits"),
        Some(2.0),
        "StepJoin did not resolve both cycle-zero factor haps during construction"
    );
    assert_eq!(
        runtime
            .get_string("patternedShrinkConstructionSteps")
            .as_deref(),
        Some("4/1")
    );

    runtime.run_gc();
    runtime.run_gc();
    runtime.run_gc();
    let values = query_active(&runtime, Fraction::ZERO, Fraction::ONE)
        .unwrap()
        .into_iter()
        .map(|hap| hap.value.show())
        .collect::<Vec<_>>();
    assert_eq!(
        runtime.get_number("patternedShrinkQueryHits"),
        Some(2.0),
        "query reused the eager shrinklist result"
    );
    assert_eq!(runtime.get_number("patternedShrinkThisMismatch"), Some(0.0));
    assert!(values.iter().any(|value| value == "owned-shrinklist-1"));
    assert!(values.iter().any(|value| value == "owned-shrinklist-2"));
    assert_eq!(
        runtime.active_pattern().expect("patterned shrink").steps(),
        Some(Fraction::int(4)),
        "late replacement incorrectly refreshed eager StepJoin metadata"
    );
    runtime
        .eval(
            r#"globalThis.patternedShrinkOwnedAlive = Number(
                 patternedShrinkKept.deref()?.marker === 'owned-shrinklist'
               )"#,
        )
        .unwrap();
    assert_eq!(
        runtime.get_number("patternedShrinkOwnedAlive"),
        Some(1.0),
        "the active PatternOfJs graph lost its receiver-owned closure value"
    );
    assert_clean(&runtime, "patterned shrink dynamic ownership");
    runtime.clear_active();
}

#[test]
fn canonical_shrink_default_helper_has_one_exact_typed_preflight() {
    let limit = rustel_core::MAX_STEPWISE_ENTRIES;

    rustel_core::reset_stepwise_entries_materialised();
    let exact = semantic_runtime(&format!("gap({limit}).shrink([0, {limit}])"));
    assert_eq!(
        rustel_core::stepwise_entries_materialised(),
        limit,
        "the canonical consumer charged or materialised the helper array twice"
    );
    query_active(&exact, Fraction::ZERO, Fraction::ZERO).unwrap();
    assert_clean(&exact, "canonical shrink exact boundary");
    exact.clear_active();

    rustel_core::reset_stepwise_entries_materialised();
    let over = semantic_runtime(&format!("gap({}).shrink([0, {}])", limit + 1, limit + 1));
    assert_eq!(
        rustel_core::stepwise_entries_materialised(),
        0,
        "oversized canonical shrink built zoom or stepcat wrappers"
    );
    assert!(matches!(
        query_active(&over, Fraction::ZERO, Fraction::ONE),
        Err(QueryError::Limit(QueryLimit::StepwiseExpansion {
            operation: "shrink/grow",
            minimum_entries,
            limit: actual,
        })) if minimum_entries == limit + 1 && actual == limit
    ));
    assert_clean(&over, "canonical shrink oversized refusal");

    over.evaluate_score("pure('recovered')", &TranspileOptions::default())
        .expect("same runtime should recover from canonical shrink refusal");
    assert_eq!(
        query_active(&over, Fraction::ZERO, Fraction::ONE).unwrap()[0]
            .value
            .show(),
        "recovered"
    );
    assert_clean(&over, "canonical shrink refusal recovery");
    over.clear_active();
}

#[test]
fn canonical_override_arrays_preflight_before_grow_mutation_and_reification() {
    let limit = rustel_core::MAX_STEPWISE_ENTRIES;

    rustel_core::reset_stepwise_entries_materialised();
    let exact = semantic_runtime(&format!(
        r#"(() => {{
             const source = gap(1);
             const returned = Array({limit}).fill(nothing);
             source.shrinklist = function () {{ return returned; }};
             const result = source.grow(1);
             globalThis.canonicalOverrideExactSame = Number(
               returned.length === {limit} && returned.every(value => value === nothing)
             );
             return result;
           }})()"#
    ));
    assert_eq!(exact.get_number("canonicalOverrideExactSame"), Some(1.0));
    assert_eq!(rustel_core::stepwise_entries_materialised(), limit);
    assert!(
        query_active(&exact, Fraction::ZERO, Fraction::ONE)
            .unwrap()
            .is_empty()
    );
    assert_clean(&exact, "canonical override exact boundary");
    exact.clear_active();

    rustel_core::reset_stepwise_entries_materialised();
    let over = semantic_runtime(&format!(
        r#"(() => {{
             globalThis.canonicalGrowReverseHits = 0;
             globalThis.canonicalGrowReduceHits = 0;
             globalThis.canonicalGrowParserHits = 0;
             setStringParser(value => {{
               globalThis.canonicalGrowParserHits++;
               return pure(value);
             }});
             const source = gap(1);
             const returned = Array({}).fill('raw');
             returned.reverse = function () {{
               globalThis.canonicalGrowReverseHits++;
               return this;
             }};
             returned.reduce = function () {{
               globalThis.canonicalGrowReduceHits++;
               return 0;
             }};
             source.shrinklist = function () {{ return returned; }};
             return source.grow(1);
           }})()"#,
        limit + 1
    ));
    assert_eq!(rustel_core::stepwise_entries_materialised(), 0);
    assert_eq!(over.get_number("canonicalGrowReverseHits"), Some(0.0));
    assert_eq!(over.get_number("canonicalGrowReduceHits"), Some(0.0));
    assert_eq!(over.get_number("canonicalGrowParserHits"), Some(0.0));
    assert!(matches!(
        query_active(&over, Fraction::ZERO, Fraction::ONE),
        Err(QueryError::Limit(QueryLimit::StepwiseExpansion {
            operation: "shrink/grow",
            minimum_entries,
            limit: actual,
        })) if minimum_entries == limit + 1 && actual == limit
    ));
    assert_clean(&over, "canonical grow override refusal");
    over.clear_active();

    rustel_core::reset_stepwise_entries_materialised();
    let grown_default = semantic_runtime(&format!(
        r#"(() => {{
             globalThis.canonicalGrownHelperIteratorHits = 0;
             const helper = Pattern.prototype.shrinklist;
             const source = gap({limit});
             source.shrinklist = function () {{
               const returned = helper.call(this, [0, {limit}]);
               returned.push(this);
               returned[Symbol.iterator] = function () {{
                 globalThis.canonicalGrownHelperIteratorHits++;
                 return Array.prototype[Symbol.iterator].call(this);
               }};
               return returned;
             }};
             return source.shrink(1);
           }})()"#
    ));
    assert_eq!(
        rustel_core::stepwise_entries_materialised(),
        limit,
        "the default helper should complete before its override grows the array"
    );
    assert_eq!(
        grown_default.get_number("canonicalGrownHelperIteratorHits"),
        Some(0.0),
        "a grown helper array reached stepcat spread after refusal"
    );
    assert!(matches!(
        query_active(&grown_default, Fraction::ZERO, Fraction::ONE),
        Err(QueryError::Limit(QueryLimit::StepwiseExpansion {
            operation: "shrink/grow",
            minimum_entries,
            limit: actual,
        })) if minimum_entries == limit + 1 && actual == limit
    ));
    assert_clean(&grown_default, "grown canonical helper handoff");
    grown_default.clear_active();
}

#[test]
fn canonical_shrink_grow_scalar_forms_emit_exact_haps() {
    const SHRINK_ONE: &[&str] = &[
        "[ 0/1 → 1/10 | 0 ]",
        "[ 1/10 → 1/5 | 1 ]",
        "[ 1/5 → 3/10 | 2 ]",
        "[ 3/10 → 2/5 | 3 ]",
        "[ 2/5 → 1/2 | 1 ]",
        "[ 1/2 → 3/5 | 2 ]",
        "[ 3/5 → 7/10 | 3 ]",
        "[ 7/10 → 4/5 | 2 ]",
        "[ 4/5 → 9/10 | 3 ]",
        "[ 9/10 → 1/1 | 3 ]",
    ];
    const SHRINK_NEGATIVE: &[&str] = &[
        "[ 0/1 → 1/10 | 0 ]",
        "[ 1/10 → 1/5 | 1 ]",
        "[ 1/5 → 3/10 | 2 ]",
        "[ 3/10 → 2/5 | 3 ]",
        "[ 2/5 → 1/2 | 0 ]",
        "[ 1/2 → 3/5 | 1 ]",
        "[ 3/5 → 7/10 | 2 ]",
        "[ 7/10 → 4/5 | 0 ]",
        "[ 4/5 → 9/10 | 1 ]",
        "[ 9/10 → 1/1 | 0 ]",
    ];
    const GROW_ONE: &[&str] = &[
        "[ 0/1 → 1/10 | 0 ]",
        "[ 1/10 → 1/5 | 0 ]",
        "[ 1/5 → 3/10 | 1 ]",
        "[ 3/10 → 2/5 | 0 ]",
        "[ 2/5 → 1/2 | 1 ]",
        "[ 1/2 → 3/5 | 2 ]",
        "[ 3/5 → 7/10 | 0 ]",
        "[ 7/10 → 4/5 | 1 ]",
        "[ 4/5 → 9/10 | 2 ]",
        "[ 9/10 → 1/1 | 3 ]",
    ];
    const GROW_NEGATIVE: &[&str] = &[
        "[ 0/1 → 1/10 | 3 ]",
        "[ 1/10 → 1/5 | 2 ]",
        "[ 1/5 → 3/10 | 3 ]",
        "[ 3/10 → 2/5 | 1 ]",
        "[ 2/5 → 1/2 | 2 ]",
        "[ 1/2 → 3/5 | 3 ]",
        "[ 3/5 → 7/10 | 0 ]",
        "[ 7/10 → 4/5 | 1 ]",
        "[ 4/5 → 9/10 | 2 ]",
        "[ 9/10 → 1/1 | 3 ]",
    ];
    const ZERO: &[&str] = &[
        "[ 0/1 → 1/16 | 0 ]",
        "[ 1/16 → 1/8 | 1 ]",
        "[ 1/8 → 3/16 | 2 ]",
        "[ 3/16 → 1/4 | 3 ]",
        "[ 1/4 → 5/16 | 0 ]",
        "[ 5/16 → 3/8 | 1 ]",
        "[ 3/8 → 7/16 | 2 ]",
        "[ 7/16 → 1/2 | 3 ]",
        "[ 1/2 → 9/16 | 0 ]",
        "[ 9/16 → 5/8 | 1 ]",
        "[ 5/8 → 11/16 | 2 ]",
        "[ 11/16 → 3/4 | 3 ]",
        "[ 3/4 → 13/16 | 0 ]",
        "[ 13/16 → 7/8 | 1 ]",
        "[ 7/8 → 15/16 | 2 ]",
        "[ 15/16 → 1/1 | 3 ]",
    ];
    const SHRINK_HALF: &[&str] = &[
        "[ 0/1 → 1/13 | 0 ]",
        "[ 1/13 → 2/13 | 1 ]",
        "[ 2/13 → 3/13 | 2 ]",
        "[ 3/13 → 4/13 | 3 ]",
        "[ 7/26 ⇜ (4/13 → 9/26) | 0 ]",
        "[ 9/26 → 11/26 | 1 ]",
        "[ 11/26 → 1/2 | 2 ]",
        "[ 1/2 → 15/26 | 3 ]",
        "[ 15/26 → 17/26 | 1 ]",
        "[ 17/26 → 19/26 | 2 ]",
        "[ 19/26 → 21/26 | 3 ]",
        "[ 10/13 ⇜ (21/26 → 11/13) | 1 ]",
        "[ 11/13 → 12/13 | 2 ]",
        "[ 12/13 → 1/1 | 3 ]",
    ];
    const GROW_NEGATIVE_HALF: &[&str] = &[
        "[ -1/26 ⇜ (0/1 → 1/26) | 1 ]",
        "[ 1/26 → 3/26 | 2 ]",
        "[ 3/26 → 5/26 | 3 ]",
        "[ 5/26 → 7/26 | 1 ]",
        "[ 7/26 → 9/26 | 2 ]",
        "[ 9/26 → 11/26 | 3 ]",
        "[ 5/13 ⇜ (11/26 → 6/13) | 0 ]",
        "[ 6/13 → 7/13 | 1 ]",
        "[ 7/13 → 8/13 | 2 ]",
        "[ 8/13 → 9/13 | 3 ]",
        "[ 9/13 → 10/13 | 0 ]",
        "[ 10/13 → 11/13 | 1 ]",
        "[ 11/13 → 12/13 | 2 ]",
        "[ 12/13 → 1/1 | 3 ]",
    ];
    const SHRINK_TWO: &[&str] = &[
        "[ 0/1 → 1/6 | 0 ]",
        "[ 1/6 → 1/3 | 1 ]",
        "[ 1/3 → 1/2 | 2 ]",
        "[ 1/2 → 2/3 | 3 ]",
        "[ 2/3 → 5/6 | 2 ]",
        "[ 5/6 → 1/1 | 3 ]",
    ];
    const GROW_TWO: &[&str] = &[
        "[ 0/1 → 1/6 | 0 ]",
        "[ 1/6 → 1/3 | 1 ]",
        "[ 1/3 → 1/2 | 0 ]",
        "[ 1/2 → 2/3 | 1 ]",
        "[ 2/3 → 5/6 | 2 ]",
        "[ 5/6 → 1/1 | 3 ]",
    ];
    const FULL: &[&str] = &[
        "[ 0/1 → 1/4 | 0 ]",
        "[ 1/4 → 1/2 | 1 ]",
        "[ 1/2 → 3/4 | 2 ]",
        "[ 3/4 → 1/1 | 3 ]",
    ];

    let cases: &[(&str, &[&str])] = &[
        ("sequence(0, 1, 2, 3).shrink(1)", SHRINK_ONE),
        ("shrink(1, sequence(0, 1, 2, 3))", SHRINK_ONE),
        ("shrink(1)(sequence(0, 1, 2, 3))", SHRINK_ONE),
        ("sequence(0, 1, 2, 3).shrink(-1)", SHRINK_NEGATIVE),
        ("sequence(0, 1, 2, 3).shrink(0)", ZERO),
        ("sequence(0, 1, 2, 3).shrink(0.5)", SHRINK_HALF),
        ("sequence(0, 1, 2, 3).shrink(2)", SHRINK_TWO),
        ("sequence(0, 1, 2, 3).shrink(5)", FULL),
        ("sequence(0, 1, 2, 3).grow(1)", GROW_ONE),
        ("grow(1, sequence(0, 1, 2, 3))", GROW_ONE),
        ("grow(1)(sequence(0, 1, 2, 3))", GROW_ONE),
        ("sequence(0, 1, 2, 3).grow(-1)", GROW_NEGATIVE),
        ("sequence(0, 1, 2, 3).grow(0)", ZERO),
        ("sequence(0, 1, 2, 3).grow(-0.5)", GROW_NEGATIVE_HALF),
        ("sequence(0, 1, 2, 3).grow(2)", GROW_TWO),
        ("sequence(0, 1, 2, 3).grow(5)", FULL),
        (
            "new Pattern(state => pure('x').query(state)).shrink(1)",
            &[],
        ),
        ("new Pattern(state => pure('x').query(state)).grow(1)", &[]),
    ];

    let runtime = JsRuntime::new().expect("the runtime builds");
    runtime
        .install_semantic_bindings()
        .expect("the bindings install");
    for &(source, expected) in cases {
        runtime
            .evaluate_score(source, &TranspileOptions::default())
            .unwrap_or_else(|error| panic!("{source}: {error}"));
        let got = query_active(&runtime, Fraction::ZERO, Fraction::ONE)
            .unwrap_or_else(|error| panic!("{source}: {error:?}"))
            .into_iter()
            .map(|hap| hap.show())
            .collect::<Vec<_>>();
        assert_eq!(got, expected, "{source}: wrong canonical result");
        assert_clean(&runtime, source);
        runtime.clear_active();
    }
}

#[test]
fn shrink_grow_invalid_infinity_never_expands() {
    let runtime = JsRuntime::new().expect("the runtime builds");
    runtime
        .install_semantic_bindings()
        .expect("the bindings install");
    for operation in ["shrink", "grow"] {
        runtime
            .evaluate_score(
                &format!("sequence(0).{operation}(0)"),
                &TranspileOptions::default(),
            )
            .unwrap();
        assert_eq!(
            query_active(&runtime, Fraction::ZERO, Fraction::ONE)
                .unwrap()
                .len(),
            1,
            "{operation}(0) control stopped producing a hap"
        );
        runtime.clear_active();

        rustel_core::reset_stepwise_entries_materialised();
        match runtime.evaluate_score(
            &format!("sequence(0).{operation}(Infinity)"),
            &TranspileOptions::default(),
        ) {
            Err(error) => {
                let text = error.to_string();
                assert!(
                    !text.contains("progressive segments"),
                    "invalid Infinity was laundered into zero expansion: {text}"
                );
            }
            Ok(_) => {
                let haps =
                    query_active(&runtime, Fraction::ZERO, Fraction::ONE).unwrap_or_default();
                assert!(
                    haps.is_empty(),
                    "{operation}(Infinity) was reinterpreted as zero: {haps:?}"
                );
                runtime.clear_active();
            }
        }
        assert_eq!(
            rustel_core::stepwise_entries_materialised(),
            0,
            "{operation}(Infinity) materialised stepwise entries"
        );
        assert_clean(&runtime, &format!("{operation}(Infinity)"));
    }
}
