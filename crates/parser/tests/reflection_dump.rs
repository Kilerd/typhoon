//! The AST dump of compile-time reflection (RFC-0016 §4.2), with spans.

mod common;

use common::stmts_dump;

#[test]
fn the_dump_shows_a_type_dispatch_and_its_patterns() {
    insta::assert_snapshot!(stmts_dump(
        "const match T {\n    struct => { 1 }\n    dict<str, V> => {}\n    U | None => {}\n    \
         list<int> => {}\n    _ => {}\n}"
    ), @r"
    Module @0..154
      FnDecl `main` @0..153
        body Block (open end) @10..153
          ConstMatch @16..151
            keyword `const match` @16..27
            subject Named `T` @28..29
            arm ConstMatchArm @40..55
              pattern Struct @40..46
              body Block @50..55
                tail Int 1 @52..53
            arm ConstMatchArm @64..82
              pattern Dict @64..76
                key Named `str` @69..72
                value Binder `V` @74..75
              body Block @80..82
            arm ConstMatchArm @91..105
              pattern Optional @91..99
                Binder `U` @91..92
              body Block @103..105
            arm ConstMatchArm @114..129
              pattern List @114..123
                Named `int` @119..122
              body Block @127..129
            arm ConstMatchArm @138..145
              pattern Wildcard @138..139
              body Block @143..145
    ");
}

#[test]
fn the_dump_shows_a_variant_dispatch_as_a_value() {
    insta::assert_snapshot!(stmts_dump("let n = const match x as v(p) { @union_tag(x) };"), @r"
    Module @0..67
      FnDecl `main` @0..66
        body Block @10..66
          Let `n` @16..63
            value ConstMatchExpr (variant) @24..63
              keyword `const match` @24..35
              subject Name `x` @36..37
              variant `v` @41..42
              payload `p` @43..44
              body Block @46..63
                tail Meta `@union_tag` @48..61
                  Name `x` @59..60
    ");
}

#[test]
fn the_dump_shows_a_const_if_chain() {
    insta::assert_snapshot!(stmts_dump(
        "const if f.index > 0 {\n    g();\n} else const if c {\n} else {\n    \
         @compile_error(\"no\");\n}"
    ), @r#"
    Module @0..127
      FnDecl `main` @0..126
        body Block (open end) @10..126
          ConstIf @16..124
            keyword `const if` @16..24
            cond Compare @25..36
              left Attribute `index` @25..32
                base Name `f` @25..26
              cmp `>` @33..34
                Int 0 @35..36
            then Block @37..57
              ExprStmt @47..50
                Call @47..50
                  callee Name `g` @47..48
            elif ElifBranch @58..81
              cond Name `c` @72..73
              body Block @74..81
            else Block @87..124
              ExprStmt @97..117
                Meta `@compile_error` @97..117
                  Str "no" @112..116
    "#);
}

#[test]
fn the_dump_shows_const_for_loops_and_field_access() {
    insta::assert_snapshot!(stmts_dump(
        "const for f in @fields(T) {\n    @field(x, f) = @type_name(f.Type);\n}\n\
         const for g in @variant_fields(v) {}"
    ), @r"
    Module @0..136
      FnDecl `main` @0..135
        body Block @10..135
          ConstFor `f` @16..92
            keyword `const for` @16..25
            iter Fields @31..41
              Named `T` @39..40
            body Block @42..92
              Assign @52..85
                target Meta `@field` @52..64
                  target Name `x` @59..60
                  desc `f` @62..63
                value Meta `@type_name` @67..85
                  Named `f.Type` @78..84
          ConstFor `g` @97..133
            keyword `const for` @97..106
            iter VariantFields `v` @112..130
            body Block @131..133
    ");
}

#[test]
fn the_dump_shows_both_forms_of_const_build() {
    insta::assert_snapshot!(stmts_dump(
        "let a = const build T for f { 0 };\nreturn const build v {};"
    ), @r"
    Module @0..82
      FnDecl `main` @0..81
        body Block @10..81
          Let `a` @16..49
            value ConstBuild @24..49
              keyword `const build` @24..35
              target Named `T` @36..37
              for `f` @42..43
              body Block @44..49
                tail Int 0 @46..47
          Return @55..78
            ConstBuild @62..78
              keyword `const build` @62..73
              target Named `v` @74..75
    ");
}
