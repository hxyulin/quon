//! The `.kconfig` file frontend for Quon.
//!
//! The library parses files and lowers declarations to `quon-model` types.
//! The `quon-kconfig` executable serves the configuration frontend protocol;
//! it does not depend on the build engine or resolve option values.

pub mod ast;
pub mod lexer;
pub mod loader;
pub mod lower;
pub mod parser;

pub use loader::load_kconfig;
pub use lower::Lowered;

use quon_model::diagnostic::Diagnostic;
use quon_model::{Expr, SourceSpan};
use std::path::Path;

/// Parse a standalone boolean expression string using the same grammar
/// the `.kconfig` parser accepts for `depends_on` / `visible_if`
/// property values (full `&&`, `||`, `!`, `(...)` precedence).
///
/// On success, returns the parsed [`Expr`]. On failure, returns a single
/// [`Diagnostic`] attributed to `origin` — the source location of the
/// call site — so the user sees the error pointing into their source
/// rather than into a synthetic internal buffer. The lexer and parser
/// both emit their own spans against an internal `<depends_on_expr>`
/// pseudo-path; we deliberately discard those and re-attach `origin`
/// because per-character offsets inside an inline expression string are
/// not visible at this layer.
pub fn parse_bool_expr(input: &str, origin: SourceSpan) -> Result<Expr, Diagnostic> {
    let pseudo_path = Path::new("<depends_on_expr>");
    let tokens =
        lexer::lex(input, pseudo_path).map_err(|diags| first_or_default(diags, &origin))?;
    parser::parse_standalone_expr(&tokens).map_err(|diags| first_or_default(diags, &origin))
}

fn first_or_default(diags: Vec<Diagnostic>, origin: &SourceSpan) -> Diagnostic {
    let msg = diags
        .into_iter()
        .next()
        .map(|d| d.message)
        .unwrap_or_else(|| "failed to parse boolean expression".to_string());
    Diagnostic::error(format!("invalid boolean expression: {msg}")).with_span(origin.clone())
}

#[cfg(test)]
mod tests {
    use super::*;
    use quon_model::Expr;

    fn origin() -> SourceSpan {
        SourceSpan::point("test.rs", 1, 1)
    }

    fn parse(s: &str) -> Result<Expr, Diagnostic> {
        parse_bool_expr(s, origin())
    }

    #[test]
    fn parses_valid_expressions() {
        let id = |s: &str| Expr::Ident(s.to_string());
        let cases = [
            ("A", id("A")),
            ("A && B", Expr::And(vec![id("A"), id("B")])),
            (
                "A || !B",
                Expr::Or(vec![id("A"), Expr::Not(Box::new(id("B")))]),
            ),
            ("true", Expr::Const(true)),
            ("false", Expr::Const(false)),
        ];
        for (input, want) in cases {
            assert_eq!(parse(input).unwrap(), want, "input {input:?}");
        }
    }

    #[test]
    fn error_on_empty() {
        let d = parse("").unwrap_err();
        assert_eq!(d.span.as_ref().unwrap().file, origin().file);
        assert!(d.message.contains("invalid boolean expression"));
    }

    #[test]
    fn error_on_dangling_and() {
        assert!(parse("A &&").is_err());
    }

    #[test]
    fn error_on_trailing_tokens() {
        assert!(parse("A B").is_err());
    }

    #[test]
    fn error_span_points_to_origin() {
        let o = SourceSpan::point("my.rs", 42, 7);
        let d = parse_bool_expr("A && ", o.clone()).unwrap_err();
        assert_eq!(d.span.unwrap(), o);
    }
}
