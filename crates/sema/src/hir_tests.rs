use super::*;
use typhoon_diag::FileId;

#[test]
fn slot_names_are_distinct_and_keep_the_first_name() {
    let span = Span::new(FileId(0), 0, 0);
    let local = |name: &str| Local {
        name: name.to_string(),
        ty: TypeId::INT,
        span,
        is_param: false,
        members_in_place: false,
    };
    // A comprehension `i` (hidden `i.1`), then two `for i` loops and a
    // shadowing `x`.
    let func = Function {
        name: "main".to_string(),
        symbol: "ty_user_main".to_string(),
        module: String::new(),
        params: Vec::new(),
        ret: TypeId::UNIT,
        locals: ["x", "i.1", "i", "i", "x"].map(local).to_vec(),
        body: Block::default(),
        span,
        tree_slots: 0,
    };
    let names = func.slot_names();
    assert_eq!(names, ["x", "i.1", "i", "i-3", "x-4"]);
    for (index, name) in names.iter().enumerate() {
        assert_eq!(&func.slot_name(LocalId(index as u32)), name);
    }
}
