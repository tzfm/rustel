//! Direct native evaluation seam for non-JavaScript score languages.
//!
//! Languages implemented here compile straight to `rustel_core::Pattern`
//! (and optional tempo / DSP graphs) without routing through `rustel_transpiler`
//! or starting QuickJS in `rustel_jsruntime`.

use rustel_core::Pattern;
use rustel_transpiler::Language;

use crate::RuntimeError;

/// Output of a native non-JavaScript language evaluation.
pub(crate) struct NativeLanguageScore {
    pub(crate) pattern: Pattern,
    pub(crate) cps: Option<f64>,
}

/// Whether `language` evaluates natively without the JavaScript transpiler or
/// QuickJS host.
pub(crate) fn is_native_language(_language: Language) -> bool {
    false
}

/// Evaluate `source` directly in Rust when `language` has a native non-JS
/// frontend. Returns `None` for languages handled by the Strudel/script path.
pub(crate) fn evaluate(
    _source: &str,
    _language: Language,
) -> Option<Result<NativeLanguageScore, RuntimeError>> {
    None
}
