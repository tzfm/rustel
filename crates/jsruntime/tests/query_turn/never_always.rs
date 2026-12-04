use super::*;

#[test]
fn raw_never_always_are_eager_host_free_and_preserve_only_returned_ownership() {
    let never_native = semantic_runtime(
        r#"(() => {
             let ignored = { marker: 'never-ignored' };
             let outer = { marker: 'never-outer' };
             let extra = { marker: 'never-extra' };
             globalThis.rawNeverNativeDroppedRefs = [
               new WeakRef(ignored), new WeakRef(outer), new WeakRef(extra)
             ];
             const source = pure('raw-never-native').setSteps(3);
             const location = { start: 4, end: 9 };
             source.__pure_loc = location;
             const query = source.query;
             const steps = source._steps;
             const pureValue = source.__pure;
             const result = Reflect.apply(Pattern.prototype._never, outer, [
               ignored, source, extra
             ]);
             globalThis.rawNeverNativeIdentity = Number(
               result === source
               && result.query === query
               && result._steps === steps
               && Object.hasOwn(result, '__pure')
               && result.__pure === pureValue
               && result.__pure_loc === location
             );
             ignored = outer = extra = null;
             return result;
           })()"#,
    );
    assert_eq!(never_native.get_number("rawNeverNativeIdentity"), Some(1.0));
    assert!(
        !never_native.active_needs_host(),
        "an exact native raw-never target became host-backed"
    );
    assert_eq!(
        never_native
            .active_pattern()
            .expect("raw never native pattern")
            .steps(),
        Some(Fraction::int(3))
    );
    for _ in 0..3 {
        never_native.run_gc();
    }
    never_native
        .eval(
            r#"globalThis.rawNeverNativeTransientsPruned = Number(
                 rawNeverNativeDroppedRefs.every(
                   ref => ref.deref() === undefined
                 )
               )"#,
        )
        .unwrap();
    assert_eq!(
        never_native.get_number("rawNeverNativeTransientsPruned"),
        Some(1.0)
    );
    assert_eq!(
        query_active(&never_native, Fraction::ZERO, Fraction::ONE).unwrap()[0]
            .value
            .show(),
        "raw-never-native"
    );
    assert_clean(&never_native, "raw never eager native target");
    never_native.clear_active();

    let always_native = semantic_runtime(
        r#"(() => {
             globalThis.rawAlwaysNativeHits = 0;
             globalThis.rawAlwaysNativeMismatch = 0;
             let transient = { marker: 'always-transient' };
             let callback = function (pat) {
               'use strict';
               rawAlwaysNativeHits++;
               if (this !== undefined || new.target !== undefined
                   || pat !== source
                   || transient.marker !== 'always-transient') {
                 rawAlwaysNativeMismatch++;
               }
               return pat;
             };
             globalThis.rawAlwaysNativeDroppedRefs = [
               new WeakRef(callback), new WeakRef(transient)
             ];
             const source = pure('raw-always-native').setSteps(5);
             const location = { start: 11, end: 17 };
             source.__pure_loc = location;
             const query = source.query;
             const steps = source._steps;
             const pureValue = source.__pure;
             const result = source._always(callback);
             globalThis.rawAlwaysNativeIdentity = Number(
               result === source
               && result.query === query
               && result._steps === steps
               && Object.hasOwn(result, '__pure')
               && result.__pure === pureValue
               && result.__pure_loc === location
             );
             callback = transient = null;
             return result;
           })()"#,
    );
    assert_eq!(always_native.get_number("rawAlwaysNativeHits"), Some(1.0));
    assert_eq!(
        always_native.get_number("rawAlwaysNativeMismatch"),
        Some(0.0)
    );
    assert_eq!(
        always_native.get_number("rawAlwaysNativeIdentity"),
        Some(1.0)
    );
    assert!(
        !always_native.active_needs_host(),
        "an eager identity raw-always return retained its callback"
    );
    assert_eq!(
        always_native
            .active_pattern()
            .expect("raw always native pattern")
            .steps(),
        Some(Fraction::int(5))
    );
    for _ in 0..3 {
        always_native.run_gc();
    }
    always_native
        .eval(
            r#"globalThis.rawAlwaysNativeTransientsPruned = Number(
                 rawAlwaysNativeDroppedRefs.every(
                   ref => ref.deref() === undefined
                 )
               )"#,
        )
        .unwrap();
    assert_eq!(
        always_native.get_number("rawAlwaysNativeTransientsPruned"),
        Some(1.0)
    );
    assert_eq!(
        query_active(&always_native, Fraction::ZERO, Fraction::ONE).unwrap()[0]
            .value
            .show(),
        "raw-always-native"
    );
    assert_eq!(
        always_native.get_number("rawAlwaysNativeHits"),
        Some(1.0),
        "raw always callback was reread during query"
    );
    assert_clean(&always_native, "raw always eager native return");
    always_native.clear_active();

    let never_owned = semantic_runtime(
        r#"(() => {
             globalThis.rawNeverOwnedQueryHits = 0;
             const makePattern = kept => new Pattern(state => {
               rawNeverOwnedQueryHits++;
               return pure(kept).query(state);
             });
             let kept = { marker: 'raw-never-owned' };
             let ignored = { marker: 'never-owned-ignored' };
             let outer = { marker: 'never-owned-outer' };
             let extra = { marker: 'never-owned-extra' };
             let target = makePattern(kept);
             globalThis.rawNeverOwnedKeptRef = new WeakRef(kept);
             globalThis.rawNeverOwnedDroppedRefs = [
               new WeakRef(ignored), new WeakRef(outer), new WeakRef(extra)
             ];
             const result = Reflect.apply(Pattern.prototype._never, outer, [
               ignored, target, extra
             ]);
             globalThis.rawNeverOwnedIdentity = Number(result === target);
             kept = ignored = outer = extra = target = null;
             return result;
           })()"#,
    );
    assert_eq!(never_owned.get_number("rawNeverOwnedIdentity"), Some(1.0));
    assert_eq!(never_owned.get_number("rawNeverOwnedQueryHits"), Some(0.0));
    assert!(
        never_owned.active_needs_host(),
        "raw never lost its exact JavaScript target ownership"
    );
    for _ in 0..3 {
        never_owned.run_gc();
    }
    never_owned
        .eval(
            r#"globalThis.rawNeverOwnedKeptAlive = Number(
                 rawNeverOwnedKeptRef.deref()?.marker === 'raw-never-owned'
               );
               globalThis.rawNeverOwnedTransientsPruned = Number(
                 rawNeverOwnedDroppedRefs.every(
                   ref => ref.deref() === undefined
                 )
               );"#,
        )
        .unwrap();
    assert_eq!(never_owned.get_number("rawNeverOwnedKeptAlive"), Some(1.0));
    assert_eq!(
        never_owned.get_number("rawNeverOwnedTransientsPruned"),
        Some(1.0)
    );
    let never_values = query_active(&never_owned, Fraction::ZERO, Fraction::ONE)
        .unwrap()
        .into_iter()
        .map(|hap| hap.value.show())
        .collect::<Vec<_>>();
    assert!(
        never_values
            .iter()
            .any(|value| value.contains("raw-never-owned")),
        "raw never JavaScript target was not queryable: {never_values:?}"
    );
    assert_eq!(never_owned.get_number("rawNeverOwnedQueryHits"), Some(1.0));
    assert_clean(&never_owned, "raw never returned ownership");
    never_owned.clear_active();

    let always_owned = semantic_runtime(
        r#"(() => {
             globalThis.rawAlwaysOwnedHits = 0;
             globalThis.rawAlwaysOwnedQueryHits = 0;
             globalThis.rawAlwaysOwnedMismatch = 0;
             const makePattern = kept => new Pattern(state => {
               rawAlwaysOwnedQueryHits++;
               return pure(kept).query(state);
             });
             let kept = { marker: 'raw-always-owned' };
             let outer = { marker: 'always-owned-outer' };
             let target = { marker: 'always-owned-target' };
             let transient = { marker: 'always-owned-transient' };
             let extra = { marker: 'always-owned-extra' };
             let callback = function (received) {
               'use strict';
               rawAlwaysOwnedHits++;
               if (this !== undefined || new.target !== undefined
                   || received !== target
                   || transient.marker !== 'always-owned-transient') {
                 rawAlwaysOwnedMismatch++;
               }
               return makePattern(kept);
             };
             globalThis.rawAlwaysOwnedKeptRef = new WeakRef(kept);
             globalThis.rawAlwaysOwnedDroppedRefs = [
               new WeakRef(outer), new WeakRef(target),
               new WeakRef(transient), new WeakRef(extra),
               new WeakRef(callback)
             ];
             const result = Reflect.apply(Pattern.prototype._always, outer, [
               callback, target, extra
             ]);
             kept = outer = target = transient = extra = callback = null;
             return result;
           })()"#,
    );
    assert_eq!(always_owned.get_number("rawAlwaysOwnedHits"), Some(1.0));
    assert_eq!(
        always_owned.get_number("rawAlwaysOwnedQueryHits"),
        Some(0.0)
    );
    assert_eq!(always_owned.get_number("rawAlwaysOwnedMismatch"), Some(0.0));
    assert!(
        always_owned.active_needs_host(),
        "raw always lost its returned JavaScript Pattern ownership"
    );
    for _ in 0..3 {
        always_owned.run_gc();
    }
    always_owned
        .eval(
            r#"globalThis.rawAlwaysOwnedKeptAlive = Number(
                 rawAlwaysOwnedKeptRef.deref()?.marker === 'raw-always-owned'
               );
               globalThis.rawAlwaysOwnedTransientsPruned = Number(
                 rawAlwaysOwnedDroppedRefs.every(
                   ref => ref.deref() === undefined
                 )
               );"#,
        )
        .unwrap();
    assert_eq!(
        always_owned.get_number("rawAlwaysOwnedKeptAlive"),
        Some(1.0)
    );
    assert_eq!(
        always_owned.get_number("rawAlwaysOwnedTransientsPruned"),
        Some(1.0)
    );
    let always_values = query_active(&always_owned, Fraction::ZERO, Fraction::ONE)
        .unwrap()
        .into_iter()
        .map(|hap| hap.value.show())
        .collect::<Vec<_>>();
    assert!(
        always_values
            .iter()
            .any(|value| value.contains("raw-always-owned")),
        "raw always JavaScript terminal was not queryable: {always_values:?}"
    );
    assert_eq!(
        always_owned.get_number("rawAlwaysOwnedHits"),
        Some(1.0),
        "raw always callback ran again during query"
    );
    assert_eq!(
        always_owned.get_number("rawAlwaysOwnedQueryHits"),
        Some(1.0)
    );
    assert_clean(&always_owned, "raw always returned ownership");
    always_owned.clear_active();
}

#[test]
fn raw_never_always_are_pool_neutral_and_preserve_nested_accounting() {
    let never_direct = assert_stepwise_zero(
        r#"(() => {
             globalThis.rawNeverDirectHits = 0;
             return pure('raw-never-direct')._never(() => {
               rawNeverDirectHits++;
               return gap(20000).shrink(0);
             });
           })()"#,
        "raw never direct pool neutrality",
    );
    assert_eq!(never_direct.get_number("rawNeverDirectHits"), Some(0.0));

    assert_stepwise_zero(
        "pure('raw-always-direct')._always(pat => pat)",
        "raw always direct pool neutrality",
    );

    let limit = rustel_core::MAX_STEPWISE_ENTRIES;
    let suppressed = assert_stepwise_zero(
        &format!(
            r#"(() => {{
                 globalThis.rawNeverSuppressedHits = 0;
                 return pure(0).polyBind(() =>
                   pure('x')._never(() => {{
                     rawNeverSuppressedHits++;
                     return gap({}).shrink(0);
                   }})
                 );
               }})()"#,
            limit + 1
        ),
        "raw never nested suppression",
    );
    assert_eq!(suppressed.get_number("rawNeverSuppressedHits"), Some(0.0));

    let exact = assert_stepwise_exact(
        &format!(
            r#"(() => {{
                 globalThis.rawAlwaysExactHits = 0;
                 return pure(0).polyBind(() =>
                   pure('x')._always(() => {{
                     rawAlwaysExactHits++;
                     return gap({limit}).shrink(0);
                   }})
                 );
               }})()"#
        ),
        limit,
        "raw always nested exact accounting",
    );
    assert_eq!(exact.get_number("rawAlwaysExactHits"), Some(1.0));

    let over = assert_stepwise_shrink_refused(
        &format!(
            r#"(() => {{
                 globalThis.rawAlwaysOverHits = 0;
                 return pure(0).polyBind(() =>
                   pure('x')._always(() => {{
                     rawAlwaysOverHits++;
                     return gap({}).shrink(0);
                   }})
                 );
               }})()"#,
            limit + 1
        ),
        limit + 1,
        "raw always nested +1 refusal",
    );
    assert_eq!(over.get_number("rawAlwaysOverHits"), Some(1.0));

    assert_stepwise_exact(
        &format!(
            r#"pure(0).polyBind(() =>
                 pure('x')._always(() => gap({limit}).shrink(0))
               )"#
        ),
        limit,
        "raw always nested recovery",
    );
}
