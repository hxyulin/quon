//! Parsed expressions retain their semantics in the core resolver.

use quon_config::prelude::*;
use quon_core::{Error, error::Result};
use quon_model::{ResolvedConfig, ResolvedValue};

/// Helper for the kconfig depends_on tests: build the base model
/// with `Quon` (project/target/profile), then load and merge a
/// kconfig file, and resolve the default profile.
///
/// Writing the kconfig to a temp file and loading it drives the
/// kconfig-parsed `depends_on` expression path end to end.
fn resolve_kconfig(kconfig: &str) -> Result<ResolvedConfig> {
    let dir = tempfile::tempdir().expect("tempdir");
    let kconfig_path = dir.path().join("options.kconfig");
    std::fs::write(&kconfig_path, kconfig).expect("write kconfig");

    let mut q = Quon::new();
    q.project("t", "1");
    q.default_target(&Target::spec("x", "t.json"));
    q.add(Profile::new("default"));
    let (mut model, diags) = quon_model::intern(q.into_raw().unwrap());
    assert!(diags.is_empty(), "{diags:?}");

    // Load kconfig and merge options/presets directly into the
    // interned BuildModel, mirroring what `script_runner::finalize`
    // does.
    let lowered = quon_kconfig::load_kconfig(&kconfig_path).expect("load kconfig");
    for (name, opt) in lowered.options {
        let _ = model.config_options.insert(name, opt);
    }
    for (name, preset) in lowered.presets {
        model.presets.insert(name, preset);
    }

    quon_core::resolve_config(&model, "default", None, dir.path(), None)
}

#[test]
fn resolve_config_depends_on_expr_and_satisfied() {
    // A && B with both A and B on → X stays at its default (true).
    let cfg = resolve_kconfig(
        r#"
        config A: bool { default = true }
        config B: bool { default = true }
        config X: bool { default = true depends_on = A && B }
        "#,
    )
    .expect("resolve");
    assert_eq!(cfg.options.get("X"), Some(&ResolvedValue::Bool(true)));
}

#[test]
fn resolve_config_depends_on_expr_and_unsatisfied() {
    // A && B but B is off → X must be forced off.
    let cfg = resolve_kconfig(
        r#"
        config A: bool { default = true }
        config B: bool { default = false }
        config X: bool { default = true depends_on = A && B }
        "#,
    );
    // The resolver pushes a diagnostic on the disable, so the
    // result is Err with a Diagnostics payload — not a hard
    // failure, but the resolver still flips X off in the model.
    // The test just confirms the diagnostic appears.
    //
    // For a plain `And(Ident, Ident)` expression the collapsed
    // resolver walks the tree to name the first unsatisfied ident
    // (B), matching the legacy dep-name wording. The generic
    // "expression is not satisfied" phrasing is reserved for shapes
    // `first_unsatisfied_ident` can't simplify (`Or`, `Not`, mixed).
    match cfg {
        Err(Error::Diagnostics(v)) => {
            assert!(
                v.iter().any(|d| d.message.contains("dependency 'B'")),
                "expected diagnostic naming B as the unsatisfied dep, got: {v:?}"
            );
        }
        other => panic!("expected Diagnostics about depends_on expression, got {other:?}"),
    }
}

#[test]
fn resolve_config_depends_on_expr_or_unsatisfied_uses_generic_message() {
    // For `A || B` with both A and B off, the expression doesn't
    // reduce to a single responsible dep, so the resolver falls
    // back to the generic "expression is not satisfied" message.
    let cfg = resolve_kconfig(
        r#"
        config A: bool { default = false }
        config B: bool { default = false }
        config X: bool { default = true depends_on = A || B }
        "#,
    );
    match cfg {
        Err(Error::Diagnostics(v)) => {
            assert!(
                v.iter()
                    .any(|d| d.message.contains("'depends_on' expression")),
                "expected generic expression-not-satisfied diagnostic, got: {v:?}"
            );
        }
        other => panic!("expected Diagnostics, got {other:?}"),
    }
}

#[test]
fn resolve_config_depends_on_expr_or_one_satisfied() {
    // A || B with only A on → X stays satisfied. This is the case
    // where flatten-based eval would WRONGLY disable X (because B
    // is off and the flat form treats it as required).
    let cfg = resolve_kconfig(
        r#"
        config A: bool { default = true }
        config B: bool { default = false }
        config X: bool { default = true depends_on = A || B }
        "#,
    )
    .expect("resolve");
    assert_eq!(cfg.options.get("X"), Some(&ResolvedValue::Bool(true)));
}

#[test]
fn resolve_config_depends_on_expr_not_inverts() {
    // !DISABLED with DISABLED off → expression is true → X enabled.
    let cfg = resolve_kconfig(
        r#"
        config DISABLED: bool { default = false }
        config X: bool { default = true depends_on = !DISABLED }
        "#,
    )
    .expect("resolve");
    assert_eq!(cfg.options.get("X"), Some(&ResolvedValue::Bool(true)));
}
