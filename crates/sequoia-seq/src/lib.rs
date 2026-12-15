#![forbid(unsafe_code)]

mod bindings;
mod check;
mod error;
mod eval;
mod ir;
mod loader;
mod lower;
mod parser;
mod resolve;
mod value;
mod warn;

pub use bindings::{ActionSig, FieldSignal, HostBindings, PropType, SeqRow, SeqRowData};
pub use check::{check, check_all};
pub use error::{SeqError, Severity};
pub use ir::{
    BinOp, CompParam, ComponentDef, DeferredDecl, DeferredKind, FnParam, GlobalConst, ImportDecl,
    LengthVal, MatchPat, SeqApp, SeqArg, SeqExpr, SeqExprKind, SeqFile, SeqFn, SeqMatchArm,
    SeqNode, SeqStmt, SeqValue, SeqWindow, StateDecl, StyleDecl, ThemeName, UnOp, Visibility,
    resolve_seq_calls,
};
pub use loader::{AppMeta, LoadedApp, SeqLoader};
pub use lower::{
    BuiltStyles, SeqTextStyle, TextWeight, build_styles, check_decls, expand_components, lower,
    lower_window, lower_window_with, lower_with, resolve_theme,
};
pub use parser::{parse, parse_all, parse_seq_file, parse_seq_file_all};
pub use resolve::{
    FsSource, MapSource, ResolvedImports, SeqSource, SourceReadError, resolve_imports,
    resolve_imports_all,
};
pub use sequoia_reactive::{Memo, Signal};

#[cfg(test)]
mod tests {
    use super::*;

    const PALETTE: &str =
        "global Palette {\n  BG_PRIM: Color = #262626\n  BCOLOR: Color = #2B2B2B\n}\n";

    const MAIN: &str = "import \"style.seq\"\napp Demo {\n  title: \"Demo\"\n  size: (200, 100)\n  window Main {\n    Container(background: Palette.BG_PRIM) {\n      Container(background: Palette.BCOLOR)\n    }\n  }\n}\n";

    fn resolved_app() -> SeqApp {
        let file = parse_seq_file("Main.seq", MAIN).expect("main must parse");
        let source = MapSource::new(&[("style.seq", PALETTE)]);
        let resolved = resolve_imports("Main.seq", file, &source).expect("import must resolve");
        resolve_seq_calls(resolved.app)
    }

    #[test]
    fn imported_global_constants_are_substituted_in_attributes() {
        let app = resolved_app();
        assert_eq!(app.globals.len(), 2);
        let node = &app.windows[0].nodes[0];
        assert!(matches!(&node.args[0].value, SeqValue::Color(hex) if hex == "262626"));
        let child = &node.children[0];
        assert!(matches!(&child.args[0].value, SeqValue::Color(hex) if hex == "2B2B2B"));
    }

    #[test]
    fn duplicate_global_constants_are_reported() {
        let mut app = resolved_app();
        app.globals.push(app.globals[0].clone());
        let errors = check_all("Main.seq", &app);
        assert!(errors.iter().any(|error| {
            error
                .to_string()
                .contains("duplicate global constant 'Palette.BG_PRIM'")
        }));
    }

    #[test]
    fn global_constant_rejects_a_mismatched_literal() {
        let error = parse_seq_file("style.seq", "global Palette { BG_PRIM: Color = 12 }\n")
            .expect_err("color constant must reject a number");
        assert!(error.to_string().contains("expects a Color literal"));
    }

    #[test]
    fn imported_styles_use_global_constants() {
        let lib = "global Palette { BCOLOR: Color = #2B2B2B }\nstyle MenuButton: Button { background: #00000000, hover: Palette.BCOLOR, }\n";
        let src = "import \"menu.seq\"\napp Demo {\n  title: \"Demo\"\n  size: (200, 100)\n  window Main {\n    Button(\"A\", style: MenuButton)\n  }\n}\n";
        let file = parse_seq_file("Main.seq", src).expect("main must parse");
        let resolved = resolve_imports("Main.seq", file, &MapSource::new(&[("menu.seq", lib)]))
            .expect("import must resolve");
        let app = resolve_seq_calls(resolved.app);
        assert_eq!(app.styles.len(), 1);
        let hover = app.styles[0]
            .args
            .iter()
            .find(|arg| arg.name == "hover")
            .expect("hover field");
        assert!(matches!(&hover.value, SeqValue::Color(hex) if hex == "2B2B2B"));
    }
}
