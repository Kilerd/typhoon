//! The LLVM IR of a program of two modules (RFC-0005 §4.6 #3): the entry
//! module keeps its bare symbols, and every item of the other module is
//! qualified with `$`.

use typhoon_diag::{Diagnostics, SourceMap, render_all};
use typhoon_loader::{MemoryProvider, load};

/// The entry module of the snapshot program.
const MAIN: &str = "import geo;
import geo.Point;

fn main() {
    let p = Point.origin();
    print(geo.norm(p), p);
}
";

/// The module it imports.
const GEO: &str = "@derive(Repr)
pub struct Point {
    x: int
    y: int
}

impl Point {
    pub fn origin() -> Self {
        return Self(x=3, y=4);
    }
}

pub fn norm(p: Point) -> int {
    return p.x * p.x + p.y * p.y;
}
";

#[test]
fn two_modules() {
    let files = MemoryProvider::with([("main.ty", MAIN), ("geo.ty", GEO)]);
    let mut sources = SourceMap::new();
    let mut diags = Diagnostics::new();
    let modules = load(&files, "main.ty".as_ref(), &mut sources, &mut diags).expect("main.ty");
    let program = typhoon_sema::check_program(&modules, &mut diags)
        .unwrap_or_else(|| panic!("{}", render_all(&diags, &sources, false)));
    let ir = typhoon_codegen::emit_program(&program);
    assert!(
        ir.contains("define internal i64 @ty_user_geo$norm("),
        "{ir}"
    );
    insta::assert_snapshot!(ir);
}
