//! How items are spelled in symbols (DESIGN §4.5, RFC-0005 §4.6 #3).
//!
//! A free function is `ty_user_<name>`, a method `ty_method_<struct>.<name>`;
//! an item of a non-entry module `a.b` is qualified as `a$b$Name`, and the
//! punctuation of a generic instance's type arguments is escaped by
//! [`symbol_safe`]. Every symbol is a plain LLVM identifier and a valid wasm
//! name, and no two items share one.

/// The symbol of the method or associated function `method` of the struct
/// `class` before escaping: `ty_method_<struct>.<method>`. Its own prefix
/// keeps it apart from every free function (`ty_user_<name>`), and a `.` —
/// which no identifier contains — separates the struct from the method, so
/// that `A.b__c` and `A__b.c` stay distinct; [`symbol_safe`]
/// escapes the punctuation of a generic struct instance's name
/// (`Stack<int>`).
pub(crate) fn method_symbol(class: &str, method: &str) -> String {
    format!("ty_method_{class}.{method}")
}

/// Mangles a user function name into its symbol (`ty_user_<name>`), so that no
/// user function can collide with a C symbol such as `main` or `write`.
pub fn mangle(name: &str) -> String {
    format!("ty_user_{name}")
}

/// The symbol spelling of a key (RFC-0005 §4.6 #3): `geo.shapes.Circle` becomes
/// `geo$shapes$Circle`; an entry-module key stays bare.
pub(crate) fn symbol_of_key(key: &str) -> String {
    key.replace('.', "$")
}

/// Turns an instance name such as `ty_user_max<list<int>>` into a symbol
/// that is a plain LLVM identifier and a valid wasm name.
///
/// Every piece of type punctuation becomes a `.` escape. No identifier may
/// contain a `.`, so the mapping is injective and an instance symbol can never
/// collide with a non-generic one:
///
/// | source | symbol |
/// |---|---|
/// | `<` | `.L` |
/// | `>` | `.G` |
/// | `, ` | `.C` |
/// | ` \| ` | `.U` |
pub(crate) fn symbol_safe(name: &str) -> String {
    let mut out = String::with_capacity(name.len() + 8);
    for c in name.chars() {
        match c {
            '<' => out.push_str(".L"),
            '>' => out.push_str(".G"),
            ',' => out.push_str(".C"),
            '|' => out.push_str(".U"),
            ' ' => {}
            c => out.push(c),
        }
    }
    out
}
