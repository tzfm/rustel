use std::path::{Path, PathBuf};

use rustel_transpiler::{
    ChainStyle, FormatOptions, LaneSpacing, TrailingCommas, TranspileOptions, format_score,
    transpile, validate_es2022,
};

fn collect_strudel_files(dir: &Path, out: &mut Vec<PathBuf>) {
    let Ok(entries) = std::fs::read_dir(dir) else {
        return;
    };
    for entry in entries.flatten() {
        let path = entry.path();
        if path.is_dir() {
            collect_strudel_files(&path, out);
        } else if path.extension().and_then(|e| e.to_str()) == Some("strudel") {
            out.push(path);
        }
    }
}

fn strip_js_comments(source: &str) -> String {
    let wrapped = format!("async function __f__() {{\n{source}\n}}");
    let allocator = oxc_allocator::Allocator::default();
    let mut parsed =
        oxc_parser::Parser::new(&allocator, &wrapped, oxc_span::SourceType::mjs()).parse();
    assert!(
        parsed.diagnostics.is_empty() && !parsed.panicked,
        "strip_js_comments failed to parse: {:?}\n{source}",
        parsed.diagnostics
    );
    // For KabelSalat `worklet('...')` string literals, normalize the inner JS
    // source without comments so moved comments inside `K(() => ...)` still
    // verify exact semantic equality of the compiled audio graph.
    struct NormalizeWorklet<'a>(&'a oxc_allocator::Allocator);
    impl<'a> oxc_ast_visit::VisitMut<'a> for NormalizeWorklet<'a> {
        fn visit_call_expression(&mut self, call: &mut oxc_ast::ast::CallExpression<'a>) {
            if let oxc_ast::ast::Expression::Identifier(id) = &call.callee
                && id.name == "worklet"
                && let Some(oxc_ast::ast::Argument::StringLiteral(lit)) = call.arguments.first_mut()
            {
                let inner_alloc = oxc_allocator::Allocator::default();
                let inner = oxc_parser::Parser::new(
                    &inner_alloc,
                    lit.value.as_str(),
                    oxc_span::SourceType::mjs(),
                )
                .parse();
                if inner.diagnostics.is_empty() && !inner.panicked {
                    let normalized = oxc_codegen::Codegen::new()
                        .with_options(oxc_codegen::CodegenOptions {
                            comments: oxc_codegen::CommentOptions::disabled(),
                            single_quote: true,
                            ..oxc_codegen::CodegenOptions::default()
                        })
                        .build(&inner.program)
                        .code;
                    lit.value = self.0.alloc_str(&normalized).into();
                    lit.raw = None;
                }
            }
            // Widget IDs (`sliderWithID('138:143', ...)` or `._pianoroll('10:20', ...)`)
            // carry source byte offsets that legitimately shift when whitespace changes.
            let is_widget_id_call = match &call.callee {
                oxc_ast::ast::Expression::Identifier(id) => id.name.ends_with("WithID"),
                oxc_ast::ast::Expression::StaticMemberExpression(m) => {
                    m.property.name.starts_with('_')
                }
                _ => false,
            };
            if is_widget_id_call
                && let Some(oxc_ast::ast::Argument::StringLiteral(lit)) = call.arguments.first_mut()
                && lit.value.contains(':')
            {
                lit.value = self.0.alloc_str("ID").into();
                lit.raw = None;
            }
            oxc_ast_visit::walk_mut::walk_call_expression(self, call);
        }
    }
    oxc_ast_visit::VisitMut::visit_program(&mut NormalizeWorklet(&allocator), &mut parsed.program);
    oxc_codegen::Codegen::new()
        .with_options(oxc_codegen::CodegenOptions {
            comments: oxc_codegen::CommentOptions::disabled(),
            single_quote: true,
            ..oxc_codegen::CodegenOptions::default()
        })
        .build(&parsed.program)
        .code
}

fn transpile_normalized(source: &str) -> String {
    let options = TranspileOptions {
        emit_mini_locations: false,
        ..TranspileOptions::default()
    };
    let out = transpile(source, &options);
    assert!(
        out.diagnostics.is_empty(),
        "transpile diagnostics: {:?}\n--- source ---\n{source}",
        out.diagnostics
    );
    // Strip comments (including inside worklet('...') strings when comparing pure JS instructions)
    // by printing the transpiled AST without comments.
    strip_js_comments(&out.output)
}

fn comment_count(source: &str) -> usize {
    let allocator = oxc_allocator::Allocator::default();
    let parsed = oxc_parser::Parser::new(&allocator, source, oxc_span::SourceType::mjs()).parse();
    parsed.program.comments.len()
}

#[test]
fn formats_all_corpus_scores_idempotently_and_preserves_transpiled_instructions() {
    let root = Path::new(env!("CARGO_MANIFEST_DIR")).join("../runtime/tests/e2e/scores");
    let mut files = Vec::new();
    collect_strudel_files(&root, &mut files);
    files.sort();
    assert!(
        !files.is_empty(),
        "expected corpus scores under {}",
        root.display()
    );

    let presets = [
        FormatOptions::default(),
        FormatOptions {
            chain_style: ChainStyle::Multiline,
            blank_lines_between_lanes: LaneSpacing::None,
            trailing_commas: TrailingCommas::None,
            semicolons: true,
            ..FormatOptions::default()
        },
        FormatOptions {
            chain_style: ChainStyle::Compact,
            blank_lines_between_lanes: LaneSpacing::Keep,
            use_tabs: true,
            line_width: 60,
            ..FormatOptions::default()
        },
    ];

    let mut checked = 0usize;
    for path in files {
        let source = std::fs::read_to_string(&path).expect("read score");
        if validate_es2022(&source).is_err() {
            continue;
        }
        let orig_transpiled = transpile_normalized(&source);
        let orig_comments = comment_count(&source);
        checked += 1;

        for opts in presets {
            let formatted = format_score(&source, &opts).unwrap_or_else(|err| {
                panic!("format failed on {} with {opts:?}: {err:?}", path.display())
            });
            let second = format_score(&formatted, &opts).unwrap_or_else(|err| {
                panic!(
                    "re-format failed on {} with {opts:?}: {err:?}\n--- formatted ---\n{formatted}",
                    path.display()
                )
            });
            assert_eq!(
                second,
                formatted,
                "not idempotent on {} with {opts:?}\n--- first ---\n{formatted}\n--- second ---\n{second}",
                path.display()
            );
            assert_eq!(
                comment_count(&formatted),
                orig_comments,
                "comment count changed on {} with {opts:?}\n--- orig ---\n{source}\n--- formatted ---\n{formatted}",
                path.display()
            );
            let new_transpiled = transpile_normalized(&formatted);
            assert_eq!(
                new_transpiled,
                orig_transpiled,
                "transpiled instructions changed on {} with {opts:?}\n--- orig ---\n{source}\n--- formatted ---\n{formatted}",
                path.display()
            );
        }
    }
    assert!(
        checked >= 50,
        "expected at least 50 corpus scores, got {checked}"
    );
}

#[test]
fn formats_all_studio_examples_and_extension_prebakes() {
    let examples_path =
        Path::new(env!("CARGO_MANIFEST_DIR")).join("../studio/assets/examples.json");
    let raw = std::fs::read_to_string(&examples_path).expect("read examples.json");
    let json: serde_json::Value = serde_json::from_str(&raw).expect("parse examples.json");
    let entries = json["entries"].as_array().expect("entries array");
    assert!(!entries.is_empty());

    let opts = FormatOptions::default();
    for entry in entries {
        let id = entry["id"].as_str().unwrap_or("?");
        let code = entry["code"].as_str().expect("code");
        if validate_es2022(code).is_err() {
            continue;
        }
        let orig = transpile_normalized(code);
        let formatted = format_score(code, &opts)
            .unwrap_or_else(|err| panic!("format failed on example {id}: {err:?}"));
        let second = format_score(&formatted, &opts)
            .unwrap_or_else(|err| panic!("reformat failed on example {id}: {err:?}"));
        assert_eq!(
            second, formatted,
            "example {id} not idempotent:\n{formatted}"
        );
        assert_eq!(
            transpile_normalized(&formatted),
            orig,
            "example {id} changed semantics:\n--- orig ---\n{code}\n--- formatted ---\n{formatted}"
        );
    }

    for asset in [
        "../ext/assets/switch_angel.strudel",
        "../ext/assets/undefined_aeon.strudel",
    ] {
        let path = Path::new(env!("CARGO_MANIFEST_DIR")).join(asset);
        let source = std::fs::read_to_string(&path).expect("read asset");
        let orig = transpile_normalized(&source);
        let formatted = format_score(&source, &opts)
            .unwrap_or_else(|err| panic!("format failed on {asset}: {err:?}"));
        let second = format_score(&formatted, &opts).expect("reformat asset");
        assert_eq!(second, formatted, "{asset} not idempotent");
        assert_eq!(
            transpile_normalized(&formatted),
            orig,
            "{asset} changed semantics"
        );
    }
}
