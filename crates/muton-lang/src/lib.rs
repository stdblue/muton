pub mod alias;
pub mod ast;
pub mod boundary_init;
pub mod header;
pub mod ir;
pub mod lexer;
pub mod parser;
pub mod token;
pub mod uml;

use std::fmt;

use ast::Program;
use lexer::{LexError, Lexer};
use parser::{ParseError, Parser};

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum CompileError {
    Lex(LexError),
    Parse(ParseError),
}

impl fmt::Display for CompileError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            CompileError::Lex(e) => write!(f, "{e}"),
            CompileError::Parse(e) => write!(f, "{e}"),
        }
    }
}

impl std::error::Error for CompileError {}

impl From<LexError> for CompileError {
    fn from(e: LexError) -> Self {
        CompileError::Lex(e)
    }
}

impl From<ParseError> for CompileError {
    fn from(e: ParseError) -> Self {
        CompileError::Parse(e)
    }
}

pub fn parse(source: &str) -> Result<Program, CompileError> {
    let tokens = Lexer::new(source).tokenize()?;
    let mut parser = Parser::new(tokens);
    Ok(parser.parse_program()?)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::ast::*;
    use crate::token::TokenKind;

    #[test]
    fn lex_numeric_literals_with_underscores() {
        let tokens = Lexer::new("0 12321 12_321 1_2345 037 0_3 051_272 0x5b 0X5B 0x_3 0x_FF_8B")
            .tokenize()
            .unwrap();
        let ints: Vec<i64> = tokens
            .into_iter()
            .filter_map(|t| match t.kind {
                TokenKind::Int(v) => Some(v),
                _ => None,
            })
            .collect();
        assert_eq!(
            ints,
            vec![
                0,
                12321,
                12321,
                12345,
                0o37,
                0o3,
                0o51272,
                0x5b,
                0x5B,
                0x3,
                0xFF8B
            ]
        );
    }

    #[test]
    fn lex_invalid_numeric_literals() {
        assert!(Lexer::new("0x").tokenize().is_err());
        assert!(Lexer::new("0x_").tokenize().is_err());
        assert!(Lexer::new("0_").tokenize().is_err());
        assert!(Lexer::new("08").tokenize().is_err());
    }

    #[test]
    fn parse_hello_world() {
        let src = r#"
/** Sample script Hello world
 *
 */

import muton.io.console;

stdout << "Hello, World!" << endl;
"#;
        let prog = parse(src).unwrap();
        assert_eq!(prog.items.len(), 2);
        assert!(matches!(
            &prog.items[0],
            Item::Import { path, .. } if path == &["muton", "io", "console"]
        ));
    }

    #[test]
    fn parse_echo_example() {
        let src = r#"
import muton.stdio;
loop { stdout << stdin; }
"#;
        let prog = parse(src).unwrap();
        assert_eq!(prog.items.len(), 2);
        assert!(matches!(&prog.items[1], Item::Stmt(Stmt::Loop { .. })));
    }

    #[test]
    fn parse_boundary_and_var_with_optional_type() {
        let src = r#"
public warding my.programs.memory.space
{
    var count : integer = 0;
    public var ratio = 1.25e-2;
}
"#;
        let prog = parse(src).unwrap();
        assert_eq!(prog.items.len(), 1);
        match &prog.items[0] {
            Item::Module {
                visibility,
                kind,
                path,
                items,
                ..
            } => {
                assert_eq!(*visibility, Visibility::Public);
                assert_eq!(*kind, SpaceKind::Warding);
                assert_eq!(path, &["my", "programs", "memory", "space"]);
                assert_eq!(items.len(), 2);
            }
            other => panic!("expected Module, got {other:?}"),
        }
    }

    #[test]
    fn parse_loop_and_modifiers() {
        let src = r#"
warding loop {
    define var i = 0;
    condition i < 10;
    i += 1;
}
unwarded while (i < 10) {
    i = i:integer + 1;
}
warding {
    i += 1;
}
"#;
        let prog = parse(src).unwrap();
        assert_eq!(prog.items.len(), 3);
        assert!(matches!(
            &prog.items[0],
            Item::Stmt(Stmt::Loop {
                modifiers: BlockModifiers {
                    warding: Some(SpaceKind::Warding)
                },
                ..
            })
        ));
        assert!(matches!(
            &prog.items[1],
            Item::Stmt(Stmt::While {
                modifiers: BlockModifiers {
                    warding: Some(SpaceKind::Unwarded)
                },
                ..
            })
        ));
        assert!(matches!(
            &prog.items[2],
            Item::Stmt(Stmt::Block {
                modifiers: BlockModifiers {
                    warding: Some(SpaceKind::Warding)
                },
                ..
            })
        ));
    }

    #[test]
    fn strict_var_accepted_and_block_or_const_strict_rejected_adr018() {
        let src = r#"
strict var locked = false;
public strict var count = 0;
inventory { strict var stock = 10; var note = ""; }
"#;
        let prog = parse(src).unwrap();
        assert_eq!(prog.items.len(), 3);
        assert!(matches!(
            &prog.items[0],
            Item::Stmt(Stmt::VarDecl(VarDecl {
                visibility: Visibility::Private,
                is_const: false,
                is_strict: true,
                ..
            }))
        ));
        assert!(matches!(
            &prog.items[1],
            Item::Stmt(Stmt::VarDecl(VarDecl {
                visibility: Visibility::Public,
                is_const: false,
                is_strict: true,
                ..
            }))
        ));
        let ir = ir::lower_to_ir(&prog, "eng0", "s_strict");
        assert!(ir.modules[0].vars[0].is_strict);
        assert!(!ir.modules[0].vars[1].is_strict);

        // ADR-018 rejections
        assert!(parse("strict { var c = 0; }").is_err());
        assert!(parse("strict loop { condition false; }").is_err());
        assert!(parse("strict warding { var c = 0; }").is_err());
        assert!(parse("strict func f() { return 1; }").is_err());
        assert!(parse("public strict func f() { return 1; }").is_err());
        assert!(parse("strict const LIMIT = 10;").is_err());
        assert!(parse("public strict const LIMIT = 10;").is_err());
        assert!(parse("loop { define strict var i = 0; condition false; }").is_err());
        assert!(parse("strict strict var x = 0;").is_err());
    }

    #[test]
    fn parse_control_flow_and_operators() {
        let src = r#"
if (a == 1) {
    x = y >> muton.math:bit_not;
} else if (a == 2) {
    x = !z;
} else {
    x += 1;
}
switch (a) {
    case 1 { y = 10; }
    default { y = 0; }
}
foreach (var item in items) {
    stdout << item;
}
"#;
        let prog = parse(src).unwrap();
        assert_eq!(prog.items.len(), 3);
    }

    #[test]
    fn ir_desugars_while_and_builds_promise_dag() {
        let src = r#"
var i = 0;
i = i + 5;

while (i < 10) {
    i = i + 1;
}
"#;
        let prog = parse(src).unwrap();
        let ir = ir::lower_to_ir(&prog, "eng0", "s0");
        assert_eq!(ir.blocks.len(), 2);

        let b0 = &ir.blocks[0];
        assert_eq!(b0.init_vars.len(), 1);
        assert_eq!(b0.init_vars[0].path, "mutonse.eng0.s0.i");
        assert_eq!(b0.init_vars[0].inferred_type, ir::InferredType::Integer);
        assert_eq!(b0.outputs, vec!["mutonse.eng0.s0.i"]);
        assert!(b0.depends_on.is_empty());

        let b1 = &ir.blocks[1];
        assert!(b1.is_loop);
        // ADR-014: `while` desugars into `Stmt::Condition` at head of `body` (3-block IR)
        assert!(matches!(b1.body.first(), Some(Stmt::Condition { .. })));
        assert_eq!(b1.inputs, vec!["mutonse.eng0.s0.i"]);
        assert_eq!(b1.outputs, vec!["mutonse.eng0.s0.i"]);
        assert_eq!(b1.depends_on, vec![0]);
    }

    #[test]
    fn ir_parallel_independent_blocks_and_warding() {
        let src = r#"
warding {
    my.space.a = 1;
}
unwarded {
    other.space.b = 2;
}
"#;
        let prog = parse(src).unwrap();
        let ir = ir::lower_to_ir(&prog, "eng0", "s1");
        assert_eq!(ir.blocks.len(), 2);
        // Independent blocks have no Promise dependency -> run in parallel!
        assert!(ir.blocks[0].depends_on.is_empty());
        assert!(ir.blocks[1].depends_on.is_empty());
        // Block 0 uses warding (parent boundary `my.space`) with write lock
        assert_eq!(ir.blocks[0].lock_targets[0].target_path, "my.space");
        assert!(ir.blocks[0].lock_targets[0].warding);
        assert_eq!(ir.blocks[0].lock_targets[0].mode, ir::LockMode::Write);
        // Block 1 is unwarded -> individual variable lock `other.space.b`
        assert_eq!(ir.blocks[1].lock_targets[0].target_path, "other.space.b");
        assert!(!ir.blocks[1].lock_targets[0].warding);
        assert_eq!(ir.blocks[1].lock_targets[0].mode, ir::LockMode::Write);
    }

    #[test]
    fn warding_vs_unwarded_lock_granularity_and_overrides() {
        let src = r#"
warding Guarded { var a = 0; }
unwarded OpenPool { var b = 0; }
{ Guarded.a = 1; }
{ OpenPool.b = 2; }
warding { OpenPool.b = 3; }
unwarded { Guarded.a = 4; }
"#;
        let prog = parse(src).unwrap();
        let ir = ir::lower_to_ir(&prog, "eng0", "s2");
        assert_eq!(ir.blocks.len(), 4);
        // `warding` boundary -> boundary lock on `mutonse.eng0.s2.Guarded`
        assert_eq!(
            ir.blocks[0].lock_targets[0].target_path,
            "mutonse.eng0.s2.Guarded"
        );
        assert!(ir.blocks[0].lock_targets[0].warding);
        // `unwarded` boundary -> per-variable lock on `mutonse.eng0.s2.OpenPool.b`
        assert_eq!(
            ir.blocks[1].lock_targets[0].target_path,
            "mutonse.eng0.s2.OpenPool.b"
        );
        assert!(!ir.blocks[1].lock_targets[0].warding);
        // Explicit `warding` block overrides `unwarded` boundary -> boundary lock on `mutonse.eng0.s2.OpenPool`
        assert_eq!(
            ir.blocks[2].lock_targets[0].target_path,
            "mutonse.eng0.s2.OpenPool"
        );
        assert!(ir.blocks[2].lock_targets[0].warding);
        // Explicit `unwarded` block overrides `warding` boundary -> per-variable lock on `mutonse.eng0.s2.Guarded.a`
        assert_eq!(
            ir.blocks[3].lock_targets[0].target_path,
            "mutonse.eng0.s2.Guarded.a"
        );
        assert!(!ir.blocks[3].lock_targets[0].warding);
    }

    #[test]
    fn conflicting_modifiers_and_removed_keywords_fail_fast() {
        // Conflicting `warding` and `unwarded` must fail fast
        assert!(parse("warding unwarded { var x = 1; }").is_err());
        assert!(parse("unwarded warding { var x = 1; }").is_err());
        assert!(parse("warding unwarded Bad { var x = 1; }").is_err());
        assert!(parse("public warding unwarded Bad { var x = 1; }").is_err());

        // Removed boundary keywords `module`, `object`, `ward` are no longer valid prefixes
        assert!(parse("module Legacy { var x = 1; }").is_err());
        assert!(parse("object Legacy { var x = 1; }").is_err());
        assert!(parse("ward Legacy { var x = 1; }").is_err());
        assert!(parse("public module Legacy { var x = 1; }").is_err());

        // `object`, `module`, and `ward` are now ordinary identifiers
        let prog = parse("var object = 1; var module = 2; var ward = 3;").unwrap();
        assert_eq!(prog.items.len(), 3);
    }

    #[test]
    fn uml_generation_all_kinds_and_formats() {
        let src = r#"
import muton.io.console;
public my.space {
    var count = 0;
}
var i = 0;
while (i < 10) {
    i = i + 1;
}
"#;
        let prog = parse(src).unwrap();
        let ir = ir::lower_to_ir(&prog, "eng0", "demo");

        let obj_m = uml::generate_uml(&ir, uml::UmlKind::Object, uml::UmlFormat::Mermaid);
        assert!(obj_m.contains("classDiagram"));
        assert!(obj_m.contains("my.space"));
        assert!(obj_m.contains("muton.io.console"));

        let obj_p = uml::generate_uml(&ir, uml::UmlKind::Object, uml::UmlFormat::PlantUml);
        assert!(obj_p.contains("@startuml"));
        assert!(obj_p.contains("my.space"));

        let seq_m = uml::generate_uml(&ir, uml::UmlKind::Sequence, uml::UmlFormat::Mermaid);
        assert!(seq_m.contains("sequenceDiagram"));
        assert!(seq_m.contains("[out] attach"));

        let dag_m = uml::generate_uml(&ir, uml::UmlKind::Dag, uml::UmlFormat::Mermaid);
        assert!(dag_m.contains("flowchart TD"));
        assert!(dag_m.contains("B0 -->|Promise| B1"));

        let dag_p = uml::generate_uml(&ir, uml::UmlKind::Dag, uml::UmlFormat::PlantUml);
        assert!(dag_p.contains("B0 --> B1 : Promise"));
    }

    #[test]
    fn numeric_types_use_integer_and_float_and_real_is_ordinary_ident() {
        let src = r#"
var n : integer = 1;
var f : float = 1.5;
var c = n:float;
var real = 2.5;
"#;
        let prog = parse(src).unwrap();
        let ir = ir::lower_to_ir(&prog, "eng0", "num");
        let vars = &ir.blocks[0].init_vars;
        assert_eq!(vars[0].inferred_type, ir::InferredType::Integer);
        assert_eq!(vars[1].inferred_type, ir::InferredType::Float);
        assert_eq!(vars[2].inferred_type, ir::InferredType::Float);
        assert_eq!(vars[3].inferred_type, ir::InferredType::Float);

        let ir_str = format!("{ir}");
        assert!(ir_str.contains(": integer"));
        assert!(ir_str.contains(": float"));
        assert!(!ir_str.contains(": real"));
    }

    #[test]
    fn const_declaration_without_var_and_const_var_rejected() {
        let prog = parse(
            r#"
const LIMIT = 100;
public const MAX_RETRY : integer = 3;
const Defaults { var port = 8080; }
"#,
        )
        .unwrap();
        assert_eq!(prog.items.len(), 3);
        assert!(matches!(
            &prog.items[0],
            Item::Stmt(Stmt::VarDecl(VarDecl {
                visibility: Visibility::Private,
                is_const: true,
                ..
            }))
        ));
        assert!(matches!(
            &prog.items[1],
            Item::Stmt(Stmt::VarDecl(VarDecl {
                visibility: Visibility::Public,
                is_const: true,
                ..
            }))
        ));
        assert!(matches!(
            &prog.items[2],
            Item::Module { is_const: true, .. }
        ));

        // Redundant `const var` must fail fast
        assert!(parse("const var LIMIT = 100;").is_err());
        assert!(parse("public const var MAX_RETRY = 3;").is_err());
    }

    #[test]
    fn dash_comment_is_removed() {
        assert!(parse("/-- dash comment --/ var x = 1;").is_err());
    }

    #[test]
    fn stream_pipe_bitshift_precedence_and_syntax() {
        // 1. `stdout << 1 <<< 4 == 16 << endl;` parses as `(stdout << ((1 <<< 4) == 16)) << endl`
        let prog = parse("stdout << 1 <<< 4 == 16 << endl;").unwrap();
        let Item::Stmt(Stmt::Expr { expr, .. }) = &prog.items[0] else {
            panic!("expected expr stmt");
        };
        let ExprKind::Binary {
            op: BinaryOp::StreamOut,
            left,
            right,
        } = &expr.kind
        else {
            panic!("expected outer StreamOut");
        };
        assert!(matches!(&right.kind, ExprKind::Ident(n) if n == "endl"));
        let ExprKind::Binary {
            op: BinaryOp::StreamOut,
            left: inner_left,
            right: inner_right,
        } = &left.kind
        else {
            panic!("expected inner StreamOut");
        };
        assert!(matches!(&inner_left.kind, ExprKind::Ident(n) if n == "stdout"));
        let ExprKind::Binary {
            op: BinaryOp::Eq,
            left: eq_left,
            right: eq_right,
        } = &inner_right.kind
        else {
            panic!("expected Eq inside StreamOut, got {:?}", inner_right.kind);
        };
        assert!(matches!(
            &eq_left.kind,
            ExprKind::Binary {
                op: BinaryOp::Shl,
                ..
            }
        ));
        assert!(matches!(&eq_right.kind, ExprKind::Literal(Literal::Int(16))));

        // 2. Stream output containing pipeline and receiverless `:integer` message
        let prog2 = parse(
            r#"stdout << "port=" << muton.env:get("PORT") >> muton.str:trim >> :integer << endl;"#,
        )
        .unwrap();
        assert_eq!(prog2.items.len(), 1);

        // 3. Compound shift assignment `<<<=` / `>>>=` and thread-first pipeline
        let prog3 = parse(
            r#"
var mask = 1 <<< 4;
mask >>>= 1;
mask <<<= 2;
var x = 5 >> ns:fn(10);
var port = muton.env:get("PORT") >> :integer >> recover (err) { return 8080; };
"#,
        )
        .unwrap();
        assert_eq!(prog3.items.len(), 5);
    }

    #[test]
    fn c_style_prefix_cast_removed_and_type_message_inferred() {
        // C-style prefix casts must fail to parse
        assert!(parse("var x = (integer)y;").is_err());
        assert!(parse("var s = (string)v;").is_err());

        // Type conversion messages `:integer` / `:float` / `:string` infer result types
        let prog = parse(
            r#"
var a = "123":integer;
var b = a:float;
user {
    var name = "Alice";
    func string {
        return "User(" + name + ")";
    }
}
"#,
        )
        .unwrap();
        let ir = ir::lower_to_ir(&prog, "eng0", "cast");
        let vars = &ir.blocks[0].init_vars;
        assert_eq!(vars[0].inferred_type, ir::InferredType::Integer);
        assert_eq!(vars[1].inferred_type, ir::InferredType::Float);
    }

    #[test]
    fn binary_literals_lvalue_constraint_and_return_scope() {
        // 1. Binary literals (valid & invalid)
        let toks = Lexer::new("0b1010 0B_1111_0000 0b_1").tokenize().unwrap();
        assert_eq!(toks[0].kind, TokenKind::Int(0b1010));
        assert_eq!(toks[1].kind, TokenKind::Int(0b1111_0000));
        assert_eq!(toks[2].kind, TokenKind::Int(1));
        assert!(Lexer::new("0b").tokenize().is_err());
        assert!(Lexer::new("0b_").tokenize().is_err());
        assert!(Lexer::new("0b102").tokenize().is_err());

        // 2. Assignment LHS must be an lvalue
        assert!(parse("stdout << a = 1;").is_err());
        assert!(parse("a >> b = 1;").is_err());
        assert!(parse("1 = 2;").is_err());
        assert!(parse("(a + b) = 1;").is_err());
        assert!(parse("a = 1; obj.x += 2; arr[0] = 3;").is_ok());

        // 3. `return` is rejected outside `func` / pipeline `recover`, and accepted inside them
        assert!(parse("return 1;").is_err());
        assert!(parse("if (true) { return 1; }").is_err());
        assert!(parse("try { var x = 1; } recover (err) { return 0; }").is_err());
        assert!(parse("func f { return 1; }").is_ok());
        assert!(parse("var x = \"a\" >> :integer >> recover (err) { return 0; };").is_ok());

        // 4. `pipe_expr` binds tighter than `==`, and `pipe_rhs` restricts to postfix/message/recover
        let eq_pipe = parse(r#"var ok = x >> muton.str:trim == "ok";"#).unwrap();
        assert_eq!(eq_pipe.items.len(), 1);
        assert!(parse("var bad = a >> b + c;").is_err());

        // 5. Trailing commas in arrays, calls, messages, and function params
        assert!(parse(
            r#"
func add(a, b,) { return a + b; }
var arr = [1, 2, 3,];
var x = add(1, 2,);
var y = obj:msg(1, 2,);
"#
        )
        .is_ok());

        // 6. `++`, `--`, and unary `~` are removed (ADR-013)
        assert!(parse("++a;").is_err());
        assert!(parse("a++;").is_err());
        assert!(parse("--a;").is_err());
        assert!(parse("a--;").is_err());
        assert!(parse("var x = ~1;").is_err());
        assert!(parse("a += 1; a -= 1;").is_ok());

        // 7. `bail` accepts 0, 1, or 2 arguments and rejects 3+ (ADR-010)
        assert!(parse("bail;").is_ok());
        assert!(parse("bail \"reason\";").is_ok());
        assert!(parse("bail 1;").is_ok());
        assert!(parse("bail 1, \"reason\";").is_ok());
        assert!(parse("bail 1, \"reason\", 3;").is_err());

        // 8. Core `null` removed & variable initializer required (ADR-011)
        assert!(parse("var x;").is_err());
        assert!(parse("var x: integer;").is_err());
        assert!(parse("var x: integer = 0;").is_ok());
        // `null` is no longer a keyword/literal
        assert!(parse("var null = 1;").is_ok());

        // 9. `switch` accepts const qualified_ident and comma-separated multiple case labels (ADR-013)
        assert!(parse(
            r#"
switch (status_code) {
    case STATUS.OK, STATUS.CREATED: { stdout << "ok"; }
    case STATUS.BAD_REQUEST, 422: { stdout << "err"; }
    default: { stdout << "other"; }
}
"#
        )
        .is_ok());

        // 10. `define` head-only (no visibility) and `condition` direct-in-loop only (ADR-014)
        assert!(parse("loop { define var i = 0; define const N = 10; condition i < N; i += 1; }").is_ok());
        assert!(parse("define var x = 1;").is_err());
        assert!(parse("condition true;").is_err());
        assert!(parse("loop { var a = 1; define var i = 0; }").is_err());
        assert!(parse("loop { define public var i = 0; }").is_err());
        assert!(parse("loop { if (true) { condition false; } }").is_err());

        // 11. `do-while` with direct `continue` emits a warning, nested loop `continue` does not (ADR-014)
        let dw_warn = ir::lower_to_ir(
            &parse("var i = 0; do { if (i == 1) { continue; } i += 1; } while (i < 3);").unwrap(),
            "eng0",
            "s0",
        );
        assert!(!dw_warn.warnings.is_empty());
        let dw_ok = ir::lower_to_ir(
            &parse("var i = 0; do { for (var j = 0; j < 2; j += 1) { continue; } i += 1; } while (i < 2);").unwrap(),
            "eng0",
            "s0",
        );
        assert!(dw_ok.warnings.is_empty());

        // 12. Contract extensions & `accessor` removed from type_keyword (ADR-016)
        assert!(parse(
            r#"
var accessor = 1;
contract UserSchema {
    const id : string;
    var age : integer;
    func label(prefix : string) : string;
}
public user : UserSchema, Serializable {
    const id = "u1";
    var age = 20;
    func label(p : string) : string { return p + id; }
}
"#
        )
        .is_ok());
    }

    #[test]
    fn ir_tracks_func_message_effects_canonical_paths_and_war_dependencies() {
        let src = r#"
bank {
    var balance = 0;
    func deposit(n) { balance = balance + n; }
    func read() { return balance; }
}
other_bank {
    var balance = 0;
    func deposit(n) { balance = balance + n; }
}
{ bank:deposit(1); }
{ bank:deposit(1); }
{ other_bank:deposit(1); }
{ var r = bank:read(); }
{ var r2 = bank:read(); }
{ bank:deposit(1); }
stdout << bank.balance << endl;
"#;
        let prog = parse(src).unwrap();
        let ir = ir::lower_to_ir(&prog, "eng0", "s_fx");
        assert_eq!(ir.blocks.len(), 7);

        // Block 0 & 1: `bank:deposit(1)` writes `mutonse.eng0.s_fx.bank.balance`, locking `mutonse.eng0.s_fx.bank` -> serialized (1 depends on 0)
        assert!(ir.blocks[0]
            .outputs
            .contains(&"mutonse.eng0.s_fx.bank.balance".to_string()));
        assert_eq!(
            ir.blocks[0].lock_targets[0].target_path,
            "mutonse.eng0.s_fx.bank"
        );
        assert_eq!(ir.blocks[1].depends_on, vec![0]);

        // Block 2: `other_bank:deposit(1)` touches independent boundary -> parallel (no deps)
        assert!(ir.blocks[2].depends_on.is_empty());

        // Block 3 & 4: `bank:read()` is statically read-only -> both depend on Block 1, NOT on each other (parallel reads!)
        assert!(ir.blocks[3].outputs.is_empty());
        assert_eq!(ir.blocks[3].depends_on, vec![1]);
        assert!(ir.blocks[4].outputs.is_empty());
        assert_eq!(ir.blocks[4].depends_on, vec![1]);

        // Block 5: `bank:deposit(1)` after two parallel readers -> WAR dependency on BOTH Block 3 and Block 4 (and WAW on 1)
        assert!(ir.blocks[5].depends_on.contains(&3));
        assert!(ir.blocks[5].depends_on.contains(&4));

        // Block 6: `stdout << bank.balance` -> RAW dependency on Block 5
        assert!(ir.blocks[6].depends_on.contains(&5));
    }

    #[test]
    fn ir_collects_io_inside_nested_for_foreach_dowhile_and_var_issue26() {
        let src = r#"
var c = 0;
var arr = [1, 2, 3];
{ for (var i = 0; i < 3; i += 1) { c += 1; } }
{ foreach (var x in arr) { var tmp = c; c = tmp + x; } }
{ do { c += 1; } while (c < 10); }
stdout << c << endl;
"#;
        let prog = parse(src).unwrap();
        let ir = ir::lower_to_ir(&prog, "eng0", "s26");
        assert_eq!(ir.blocks.len(), 5);
        // Block 1 (`{ for ... }`) reads & writes `c`, depends on Block 0, does NOT leak loop var `i`
        assert!(ir.blocks[1].inputs.contains(&"mutonse.eng0.s26.c".to_string()));
        assert!(ir.blocks[1].outputs.contains(&"mutonse.eng0.s26.c".to_string()));
        assert!(!ir.blocks[1].inputs.iter().any(|p| p.ends_with(".i")));
        assert_eq!(ir.blocks[1].depends_on, vec![0]);

        // Block 2 (`{ foreach ... }`) reads `arr` and reads/writes `c`, does NOT leak `x` or `tmp`
        assert!(ir.blocks[2].inputs.contains(&"mutonse.eng0.s26.arr".to_string()));
        assert!(ir.blocks[2].outputs.contains(&"mutonse.eng0.s26.c".to_string()));
        assert!(!ir.blocks[2].inputs.iter().any(|p| p.ends_with(".x") || p.ends_with(".tmp")));
        assert!(ir.blocks[2].depends_on.contains(&1));

        // Block 3 (`{ do ... while ... }`) reads/writes `c`, depends on Block 2
        assert!(ir.blocks[3].outputs.contains(&"mutonse.eng0.s26.c".to_string()));
        assert!(ir.blocks[3].depends_on.contains(&2));

        // Block 4 (`stdout << c`) depends on Block 3
        assert!(ir.blocks[4].depends_on.contains(&3));
    }

    #[test]
    fn ir_tracks_muton_fs_dependencies_for_serialize_and_restore_issue29() {
        let src = r#"
import muton.serializable;
o { var n = 5; var s = "a"; }
o:serialize("binary", "target/test.bin");
p { var n = 0; var s = ""; }
p:restore("target/test.bin");
q { var n = 0; var s = ""; }
q:restore("target/test.bin");
{ var mem = o:serialize("text"); }
"#;
        let prog = parse(src).unwrap();
        let ir = ir::lower_to_ir(&prog, "eng0", "s29");
        assert_eq!(ir.blocks.len(), 4);

        // Block 0: `o:serialize("binary", "target/test.bin")` writes `muton.fs`
        assert!(ir.blocks[0].outputs.contains(&"muton.fs".to_string()));

        // Block 1: `p:restore(...)` reads `muton.fs` -> RAW dependency on Block 0
        assert!(ir.blocks[1].inputs.contains(&"muton.fs".to_string()));
        assert!(!ir.blocks[1].outputs.contains(&"muton.fs".to_string()));
        assert_eq!(ir.blocks[1].depends_on, vec![0]);

        // Block 2: `q:restore(...)` reads `muton.fs` -> depends on Block 0, NOT on Block 1 (parallel restore reads!)
        assert!(ir.blocks[2].inputs.contains(&"muton.fs".to_string()));
        assert_eq!(ir.blocks[2].depends_on, vec![0]);

        // Block 3: in-memory `o:serialize("text")` does NOT touch `muton.fs`
        assert!(!ir.blocks[3].inputs.contains(&"muton.fs".to_string()));
        assert!(!ir.blocks[3].outputs.contains(&"muton.fs".to_string()));
        assert!(ir.blocks[3].depends_on.is_empty());
    }

    #[test]
    fn header_warding_and_unwarded_flags_issue25() {
        let h_w = header::parse_header_str("//! muton:warding\nvar x = 1;").unwrap();
        assert_eq!(h_w.warding, Some(ast::SpaceKind::Warding));

        let h_u = header::parse_header_str("//! muton:unwarded\nvar x = 1;").unwrap();
        assert_eq!(h_u.warding, Some(ast::SpaceKind::Unwarded));

        // Value-less flags reject values, duplicates, and conflicts
        assert!(header::parse_header_str("//! muton:warding true\n").is_err());
        assert!(header::parse_header_str("//! muton:unwarded false\n").is_err());
        assert!(header::parse_header_str("//! muton:warding\n//! muton:warding\n").is_err());
        assert!(header::parse_header_str("//! muton:warding\n//! muton:unwarded\n").is_err());
    }

    #[test]
    fn parse_script_include_syntax_issue27() {
        // Accepted forms
        let p = parse(
            r#"
            warding util "./libs/my_util.mtn";
            unwarded counters "./libs/counters.mtn";
            warding my.tools "../shared/my tools.mtn";
            func load_plugin() {
                unwarded plugin "./libs/plugin.mtn";
            }
            if (true) {
                warding impl "./fast.mtn";
            } else {
                warding impl "./safe.mtn";
            }
            "#,
        )
        .unwrap();
        assert_eq!(p.items.len(), 5);

        // Rejected forms
        assert!(parse(r#"util "./libs/my_util.mtn";"#).is_err()); // missing warding/unwarded
        assert!(parse(r#"warding util : Serializable "./libs/my_util.mtn";"#).is_err()); // contract forbidden
        assert!(parse(r#"public warding util "./libs/my_util.mtn";"#).is_err()); // visibility forbidden
        assert!(parse(r#"import "./std/muton/str.mtn";"#).is_err()); // file-path import removed
    }

    #[test]
    fn import_alias_use_alias_and_placement_issue18() {
        // Accepted forms
        let mut prog = parse(
            r#"
            import muton.str as s;
            use muton.str as s2;
            tools {
                use muton.str as s3;
            }
            func f() {
                use muton.str as s4;
                return s4:upper("a");
            }
            if (true) {
                use muton.str as s5;
            }
            "#,
        )
        .unwrap();
        alias::resolve_aliases_and_check_imports(&mut prog).unwrap();

        // Rejected: import inside boundary or func/control block
        assert!(parse("tools { import muton.str; }").is_err());
        assert!(parse("func f() { import muton.str; }").is_err());
        assert!(parse("if (true) { import muton.str; }").is_err());

        // Rejected: use before import (by module path or alias)
        let mut bad_order_path = parse(
            r#"
            stdout << muton.str:upper("hi");
            import muton.str;
            "#,
        )
        .unwrap();
        assert_eq!(
            alias::resolve_aliases_and_check_imports(&mut bad_order_path)
                .unwrap_err()
                .code,
            "import.order"
        );

        let mut bad_order_alias = parse(
            r#"
            stdout << s:upper("hi");
            import muton.str as s;
            "#,
        )
        .unwrap();
        assert_eq!(
            alias::resolve_aliases_and_check_imports(&mut bad_order_alias)
                .unwrap_err()
                .code,
            "import.order"
        );

        // Rejected: same-scope alias collision
        let mut collision = parse(
            r#"
            use a.b as x;
            use c.d as x;
            "#,
        )
        .unwrap();
        assert_eq!(
            alias::resolve_aliases_and_check_imports(&mut collision)
                .unwrap_err()
                .code,
            "name.collision"
        );
    }

    #[test]
    fn v021_parse_and_ir_lambda_explicit_capture_adr020() {
        // Accepted lambda forms in call / message argument positions
        let prog = parse(
            r#"
            var a = 10;
            opt { var port = 8080; }
            var r = apply(func [a, opt.port](x) : integer { return x + a + port; }, 5);
            var r2 = apply(func (x) { return x * 2; }, 5);
            var r3 = apply(func [](x) { return x + 1; }, 5);
            var r4 = obj:map(func [a](x) { return x + a; });
            "#,
        )
        .unwrap();
        let ir = ir::lower_to_ir(&prog, "eng0", "s_lam");
        // Block for `var r = apply(func [a, opt.port]...` must record captured paths as `[in]`
        let apply_block = ir
            .blocks
            .iter()
            .find(|b| b.init_vars.iter().any(|v| v.name == "r"))
            .expect("expected block initializing r");
        assert!(
            apply_block
                .inputs
                .iter()
                .any(|p| p == "mutonse.eng0.s_lam.a"),
            "inputs={:?}",
            apply_block.inputs
        );
        assert!(
            apply_block
                .inputs
                .iter()
                .any(|p| p == "mutonse.eng0.s_lam.opt.port"),
            "inputs={:?}",
            apply_block.inputs
        );

        // Lambda body side effects (calling a global func that mutates a boundary) merge into enclosing block
        let prog_fx = parse(
            r#"
            counter { var n = 0; }
            func bump() { counter.n += 1; }
            func run_cb(f) { f(1); }
            { run_cb(func [](x) { bump(); return x; }); }
            { var after = counter.n; }
            "#,
        )
        .unwrap();
        let ir_fx = ir::lower_to_ir(&prog_fx, "eng0", "s_lam_fx");
        assert!(
            ir_fx.blocks[0]
                .outputs
                .contains(&"mutonse.eng0.s_lam_fx.counter.n".to_string()),
            "block0 outputs={:?}",
            ir_fx.blocks[0].outputs
        );
        assert!(
            ir_fx.blocks[1].depends_on.contains(&0),
            "block1 depends_on={:?}",
            ir_fx.blocks[1].depends_on
        );

        // Rejected: lambda outside call/message argument positions
        assert!(parse("var f = func (x) { return x; };").is_err());
        assert!(parse("var arr = [func (x) { return x; }];").is_err());
        assert!(parse("func f() { return func (x) { return x; }; }").is_err());
        // Rejected: shorthand arrow lambda (ADR-021)
        assert!(parse("items >> muton.array:map((x) => x * 2);").is_err());
        assert!(parse("items >> muton.array:map([](x) => { return x * 2; });").is_err());
    }

    #[test]
    fn v022_ir_tracks_named_func_arg_and_muton_array_pipeline_adr021() {
        let prog = parse(
            r#"
            import muton.array;
            log { var count = 0; }
            func record(x) { log.count += 1; return x * 2; }
            var items = [1, 2, 3];
            var limit = 2;
            { var out = items >> muton.array:filter(func [limit](x) { return x >= limit; }) >> muton.array:map(record); }
            { var total = log.count; }
            "#,
        )
        .unwrap();
        let ir = ir::lower_to_ir(&prog, "eng0", "s_arr_fx");
        let map_idx = ir
            .blocks
            .iter()
            .position(|b| b.init_vars.iter().any(|v| v.name == "out"))
            .expect("expected block initializing out");
        let read_idx = ir
            .blocks
            .iter()
            .position(|b| b.init_vars.iter().any(|v| v.name == "total"))
            .expect("expected block initializing total");
        assert!(
            ir.blocks[map_idx]
                .inputs
                .contains(&"mutonse.eng0.s_arr_fx.limit".to_string()),
            "inputs={:?}",
            ir.blocks[map_idx].inputs
        );
        assert!(
            ir.blocks[map_idx]
                .outputs
                .contains(&"mutonse.eng0.s_arr_fx.log.count".to_string()),
            "outputs={:?}",
            ir.blocks[map_idx].outputs
        );
        assert!(
            ir.blocks[read_idx].depends_on.contains(&map_idx),
            "depends_on={:?}",
            ir.blocks[read_idx].depends_on
        );
    }

    #[test]
    fn v025_nested_func_message_and_sibling_ir() {
        // #34: nested named func declaration produces a clear non-lambda error
        let err = parse(
            r#"
            func outer(x) {
                func inner(y) { return y + 1; }
                return inner(x);
            }
            "#,
        )
        .unwrap_err();
        let msg = err.to_string();
        assert!(
            msg.contains("nested named 'func'") && !msg.contains("lambda expressions"),
            "unexpected error message: {msg}"
        );

        // #33: sibling func call inside a boundary func tracks write effects in IR
        let prog = parse(
            r#"
            c {
                var n = 0;
                func inc { n += 1; }
                func inc2 { inc(); inc(); }
            }
            { c:inc2; }
            { var v = c.n; }
            "#,
        )
        .unwrap();
        let ir = ir::lower_to_ir(&prog, "eng0", "s_sib");
        assert!(
            ir.blocks[0]
                .outputs
                .contains(&"mutonse.eng0.s_sib.c.n".to_string()),
            "block0 outputs={:?}",
            ir.blocks[0].outputs
        );
        assert!(
            ir.blocks[1].depends_on.contains(&0),
            "block1 depends_on={:?}",
            ir.blocks[1].depends_on
        );
    }

    #[test]
    fn too_deep_scripts_are_rejected_instead_of_overflowing_the_stack() {
        // Unoptimized builds use far larger stack frames than the 2 MB of a test thread allows for.
        std::thread::Builder::new()
            .stack_size(16 * 1024 * 1024)
            .spawn(reject_too_deep_scripts)
            .unwrap()
            .join()
            .unwrap();
    }

    fn reject_too_deep_scripts() {
        let wrap = |n: usize, open: &str, mid: &str, close: &str| {
            format!("{}{mid}{}", open.repeat(n), close.repeat(n))
        };
        for deep in [
            wrap(50_000, "(", "1", ")") + ";",
            wrap(50_000, "[", "1", "]") + ";",
            wrap(50_000, "{", "", "}"),
            wrap(50_000, "m {", "", "}"),
            wrap(50_000, "if (true) {", "", "}"),
            "!".repeat(50_000) + "true;",
            "1".to_string() + &" + 1".repeat(50_000) + ";",
            "a".to_string() + &":string".repeat(50_000) + ";",
            "a".to_string() + &" >> f".repeat(50_000) + ";",
        ] {
            let err = crate::parse(&deep).unwrap_err().to_string();
            assert!(err.contains("limit:"), "{err}");
        }
    }
}
