//! IR tests for allocation-free `str`-slice dict/set key lowering.

fn ir_of(source: &str) -> String {
    typhoon_codegen::compile_to_llvm_ir("dict_slice.ty", source)
        .unwrap_or_else(|diags| panic!("{}", diags.join("\n")))
}

#[test]
fn direct_slice_dict_and_set_keys_avoid_ty_str_slice() {
    let ir = ir_of(
        r#"
fn main() {
    let s = "abcdef"
    let d: dict<str, int> = {}
    d[s[1:4]] = d.get(s[1:4], 0) + 1
    if s[1:4] in d {
        print(d[s[1:4]])
        print(d.pop(s[1:4], 0))
    }
    let st: set<str> = set()
    st.add(s[0:2])
    st.discard(s[0:2])
}
"#,
    );
    assert!(ir.contains("@ty_dict_find_str_slice"), "{ir}");
    assert!(ir.contains("@ty_dict_insert_str_slice"), "{ir}");
    assert!(ir.contains("@ty_dict_get_str_slice"), "{ir}");
    assert!(ir.contains("@ty_dict_remove_str_slice"), "{ir}");
    assert!(
        !ir.contains("@ty_str_slice"),
        "direct slice keys must not materialize via @ty_str_slice:\n{ir}"
    );
}

#[test]
fn slice_only_local_used_as_dict_key_avoids_ty_str_slice() {
    let ir = ir_of(
        r#"
fn count_kmers(seq: str, k: int) -> dict<str, int> {
    let counts: dict<str, int> = {}
    for i in range(len(seq) - k + 1) {
        let key = seq[i:i + k]
        counts[key] = counts.get(key, 0) + 1
    }
    return counts
}

fn main() {
    let c = count_kmers("acgtacgt", 3)
    print(len(c))
}
"#,
    );
    assert!(ir.contains("@ty_dict_find_str_slice"), "{ir}");
    assert!(ir.contains("@ty_dict_insert_str_slice"), "{ir}");
    assert!(
        !ir.contains("@ty_str_slice"),
        "slice-only local key must not call @ty_str_slice:\n{ir}"
    );
}

#[test]
fn escaping_slice_local_falls_back_to_ty_str_slice() {
    let ir = ir_of(
        r#"
fn main() {
    let s = "abcdef"
    let d: dict<str, int> = {}
    let key = s[1:4]
    print(key)
    d[key] = 1
}
"#,
    );
    assert!(ir.contains("@ty_str_slice"), "{ir}");
    assert!(!ir.contains("@ty_dict_insert_str_slice"), "{ir}");
}

#[test]
fn plain_dict_program_declares_no_slice_helpers() {
    let ir = ir_of(
        r#"
fn main() {
    let d: dict<str, int> = {"a": 1}
    print(d.get("a", 0))
}
"#,
    );
    assert!(!ir.contains("_str_slice"), "{ir}");
}
