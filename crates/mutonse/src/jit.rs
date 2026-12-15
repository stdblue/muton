//! LLVM JIT backend (`inkwell`) for mutonse.
//!
//! When built with `--features llvm-jit` (and `LLVM_SYS_180_PREFIX` configured),
//! numeric/integer blocks and loops are compiled directly to native machine code
//! via LLVM's JIT execution engine. Dynamic operations (strings, streams, arrays)
//! transparently fall back to the interpreter executor.

use std::collections::{BTreeMap, BTreeSet};

use muton_lang::ir::IrBlock;

use crate::executor::{
    execute_block as execute_interpreter, BlockExecResult, FuncRegistry, RuntimeError,
};
use crate::stdio::StdioContext;
use crate::value::Value;

/// Execution backend selection for `mutonse`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum ExecutionMode {
    /// Pure Rust interpreter (always available, zero external dependencies).
    #[default]
    Interpreter,
    /// LLVM JIT via `inkwell` (falls back to interpreter for dynamic/unsupported ops;
    /// returns an error if `llvm-jit` feature was not enabled at compile time).
    LlvmJit,
}

impl ExecutionMode {
    pub fn is_llvm_available() -> bool {
        cfg!(feature = "llvm-jit")
    }
}

/// Dispatch a block to the chosen execution backend.
pub fn execute_block_with_mode(
    block: &IrBlock,
    working_copy: BTreeMap<String, Value>,
    const_paths: BTreeSet<String>,
    frozen_paths: BTreeSet<String>,
    mode: ExecutionMode,
    engine_id: &str,
    funcs: &FuncRegistry,
    stdio: &StdioContext,
) -> Result<BlockExecResult, RuntimeError> {
    match mode {
        ExecutionMode::Interpreter => execute_interpreter(
            block,
            working_copy,
            const_paths,
            frozen_paths,
            engine_id,
            funcs,
            stdio,
        ),
        ExecutionMode::LlvmJit => execute_llvm_jit(
            block,
            working_copy,
            const_paths,
            frozen_paths,
            engine_id,
            funcs,
            stdio,
        ),
    }
}

#[cfg(not(feature = "llvm-jit"))]
fn execute_llvm_jit(
    _block: &IrBlock,
    _working_copy: BTreeMap<String, Value>,
    _const_paths: BTreeSet<String>,
    _frozen_paths: BTreeSet<String>,
    _engine_id: &str,
    _funcs: &FuncRegistry,
    _stdio: &StdioContext,
) -> Result<BlockExecResult, RuntimeError> {
    Err(RuntimeError::new(
        "LLVM JIT backend is not enabled in this build. Rebuild with `--features llvm-jit` (see docs/llvm-setup.md).",
    ))
}

#[cfg(feature = "llvm-jit")]
fn execute_llvm_jit(
    block: &IrBlock,
    working_copy: BTreeMap<String, Value>,
    const_paths: BTreeSet<String>,
    frozen_paths: BTreeSet<String>,
    engine_id: &str,
    funcs: &FuncRegistry,
    stdio: &StdioContext,
) -> Result<BlockExecResult, RuntimeError> {
    match llvm_impl::try_execute_integer_block(block, &working_copy)? {
        Some(res) => Ok(res),
        // Hybrid fallback: blocks touching strings, streams, floats, or arrays run via interpreter
        None => execute_interpreter(
            block,
            working_copy,
            const_paths,
            frozen_paths,
            engine_id,
            funcs,
            stdio,
        ),
    }
}

#[cfg(feature = "llvm-jit")]
mod llvm_impl {
    use std::collections::{BTreeMap, HashMap};

    use inkwell::builder::Builder;
    use inkwell::context::Context;
    use inkwell::values::{IntValue, PointerValue};
    use inkwell::{IntPredicate, OptimizationLevel};
    use muton_lang::ast::*;
    use muton_lang::ir::IrBlock;

    use crate::executor::{BlockExecResult, RuntimeError};
    use crate::value::Value;

    /// Attempt to compile and JIT-execute a pure integer block (including `loop` / `while`)
    /// using LLVM (`inkwell`). Returns `Ok(None)` if the block uses dynamic features
    /// that should fall back to the interpreter.
    pub fn try_execute_integer_block(
        block: &IrBlock,
        working_copy: &BTreeMap<String, Value>,
    ) -> Result<Option<BlockExecResult>, RuntimeError> {
        // Collect all referenced variable paths and verify they are i64-compatible
        let mut short_to_full: HashMap<String, String> = HashMap::new();
        let mut ordered_paths: Vec<String> = Vec::new();
        let mut path_to_slot: HashMap<String, usize> = HashMap::new();

        let mut register_path = |short: &str, full: &str| {
            short_to_full.insert(short.to_string(), full.to_string());
            if !path_to_slot.contains_key(full) {
                let idx = ordered_paths.len();
                ordered_paths.push(full.to_string());
                path_to_slot.insert(full.to_string(), idx);
            }
        };

        for p in block.inputs.iter().chain(block.outputs.iter()) {
            let short = p.rsplit_once('.').map_or(p.as_str(), |(_, s)| s);
            register_path(short, p);
        }
        for v in &block.init_vars {
            register_path(&v.name, &v.path);
        }

        // Prepare flat i64 state buffer passed to JIT function: `extern "C" fn(*mut i64)`
        let mut slots: Vec<i64> = Vec::with_capacity(ordered_paths.len());
        for p in &ordered_paths {
            match working_copy.get(p) {
                Some(Value::Int(n)) => slots.push(*n),
                Some(Value::Bool(b)) => slots.push(if *b { 1 } else { 0 }),
                Some(Value::Null) | None => slots.push(0),
                // Any non-integer value -> gracefully fall back to interpreter
                Some(_) => return Ok(None),
            }
        }

        // Verify all statements/expressions in the block are supported by the integer JIT subset
        if !block_is_jit_eligible(block) {
            return Ok(None);
        }

        let context = Context::create();
        let module = context.create_module(&format!("muton_{}", block.label));
        let builder = context.create_builder();

        let i64_type = context.i64_type();
        let ptr_type = context.ptr_type(inkwell::AddressSpace::default());
        let void_type = context.void_type();
        let fn_type = void_type.fn_type(&[ptr_type.into()], false);
        let func = module.add_function("muton_block_entry", fn_type, None);

        let entry_bb = context.append_basic_block(func, "entry");
        builder.position_at_end(entry_bb);

        let base_ptr = func
            .get_nth_param(0)
            .expect("missing slots param")
            .into_pointer_value();

        // Allocate local LLVM stack slots and load initial values from `base_ptr[i]`
        let mut allocas: Vec<PointerValue<'_>> = Vec::with_capacity(ordered_paths.len());
        for (idx, path) in ordered_paths.iter().enumerate() {
            let alloca = builder
                .build_alloca(i64_type, path)
                .map_err(|e| RuntimeError::new(format!("LLVM alloca failed: {e}")))?;
            let gep = unsafe {
                builder
                    .build_gep(
                        i64_type,
                        base_ptr,
                        &[i64_type.const_int(idx as u64, false)],
                        "slot_in",
                    )
                    .map_err(|e| RuntimeError::new(format!("LLVM gep failed: {e}")))?
            };
            let init_val = builder
                .build_load(i64_type, gep, "load_in")
                .map_err(|e| RuntimeError::new(format!("LLVM load failed: {e}")))?;
            builder
                .build_store(alloca, init_val)
                .map_err(|e| RuntimeError::new(format!("LLVM store failed: {e}")))?;
            allocas.push(alloca);
        }

        let mut cg = Codegen {
            context: &context,
            builder: &builder,
            short_to_full: &short_to_full,
            path_to_slot: &path_to_slot,
            allocas: &allocas,
        };

        if block.is_loop {
            let cond_bb = context.append_basic_block(func, "loop_cond");
            let body_bb = context.append_basic_block(func, "loop_body");
            let after_bb = context.append_basic_block(func, "loop_after");
            let exit_bb = context.append_basic_block(func, "loop_exit");

            builder
                .build_unconditional_branch(cond_bb)
                .map_err(|e| RuntimeError::new(format!("LLVM br failed: {e}")))?;

            builder.position_at_end(cond_bb);
            if let Some(cond) = &block.before_loop_condition {
                let c_val = cg.emit_expr(cond)?;
                let zero = i64_type.const_zero();
                let cmp = builder
                    .build_int_compare(IntPredicate::NE, c_val, zero, "cond_nz")
                    .map_err(|e| RuntimeError::new(format!("LLVM icmp failed: {e}")))?;
                builder
                    .build_conditional_branch(cmp, body_bb, exit_bb)
                    .map_err(|e| RuntimeError::new(format!("LLVM cbr failed: {e}")))?;
            } else {
                builder
                    .build_unconditional_branch(body_bb)
                    .map_err(|e| RuntimeError::new(format!("LLVM br failed: {e}")))?;
            }

            builder.position_at_end(body_bb);
            for stmt in &block.body {
                cg.emit_stmt(stmt)?;
            }
            builder
                .build_unconditional_branch(after_bb)
                .map_err(|e| RuntimeError::new(format!("LLVM br failed: {e}")))?;

            builder.position_at_end(after_bb);
            if let Some(cond) = &block.after_loop_condition {
                let c_val = cg.emit_expr(cond)?;
                let zero = i64_type.const_zero();
                let cmp = builder
                    .build_int_compare(IntPredicate::NE, c_val, zero, "after_nz")
                    .map_err(|e| RuntimeError::new(format!("LLVM icmp failed: {e}")))?;
                builder
                    .build_conditional_branch(cmp, cond_bb, exit_bb)
                    .map_err(|e| RuntimeError::new(format!("LLVM cbr failed: {e}")))?;
            } else {
                builder
                    .build_unconditional_branch(cond_bb)
                    .map_err(|e| RuntimeError::new(format!("LLVM br failed: {e}")))?;
            }

            builder.position_at_end(exit_bb);
        } else {
            for stmt in &block.body {
                cg.emit_stmt(stmt)?;
            }
        }

        // Store updated slots back to `base_ptr[i]`
        for (idx, alloca) in allocas.iter().enumerate() {
            let val = builder
                .build_load(i64_type, *alloca, "load_out")
                .map_err(|e| RuntimeError::new(format!("LLVM load failed: {e}")))?;
            let gep = unsafe {
                builder
                    .build_gep(
                        i64_type,
                        base_ptr,
                        &[i64_type.const_int(idx as u64, false)],
                        "slot_out",
                    )
                    .map_err(|e| RuntimeError::new(format!("LLVM gep failed: {e}")))?
            };
            builder
                .build_store(gep, val)
                .map_err(|e| RuntimeError::new(format!("LLVM store failed: {e}")))?;
        }
        builder
            .build_return(None)
            .map_err(|e| RuntimeError::new(format!("LLVM ret failed: {e}")))?;

        let exec_engine = module
            .create_jit_execution_engine(OptimizationLevel::Default)
            .map_err(|e| RuntimeError::new(format!("LLVM JIT engine creation failed: {e}")))?;

        unsafe {
            let jit_fn = exec_engine
                .get_function::<unsafe extern "C" fn(*mut i64)>("muton_block_entry")
                .map_err(|e| RuntimeError::new(format!("LLVM JIT lookup failed: {e}")))?;
            jit_fn.call(slots.as_mut_ptr());
        }

        let mut changes = BTreeMap::new();
        for out_path in &block.outputs {
            if let Some(&idx) = path_to_slot.get(out_path) {
                changes.insert(out_path.clone(), Value::Int(slots[idx]));
            }
        }

        Ok(Some(BlockExecResult {
            changes,
            stdout: String::new(),
            stderr: String::new(),
            last_expr_value: None,
        }))
    }

    struct Codegen<'a, 'ctx> {
        context: &'ctx Context,
        builder: &'a Builder<'ctx>,
        short_to_full: &'a HashMap<String, String>,
        path_to_slot: &'a HashMap<String, usize>,
        allocas: &'a [PointerValue<'ctx>],
    }

    impl<'a, 'ctx> Codegen<'a, 'ctx> {
        fn lookup_alloca(&self, expr: &Expr) -> Result<PointerValue<'ctx>, RuntimeError> {
            let full = match &expr.kind {
                ExprKind::Ident(name) => self
                    .short_to_full
                    .get(name)
                    .cloned()
                    .unwrap_or_else(|| name.clone()),
                ExprKind::Member { .. } => extract_member(expr)
                    .ok_or_else(|| RuntimeError::new("unsupported member target in JIT"))?,
                _ => return Err(RuntimeError::new("unsupported assignment target in JIT")),
            };
            let idx = *self
                .path_to_slot
                .get(&full)
                .ok_or_else(|| RuntimeError::new(format!("unknown JIT variable '{full}'")))?;
            Ok(self.allocas[idx])
        }

        fn emit_stmt(&mut self, stmt: &Stmt) -> Result<(), RuntimeError> {
            match stmt {
                Stmt::Expr { expr, .. } => {
                    self.emit_expr(expr)?;
                    Ok(())
                }
                Stmt::Empty(_) => Ok(()),
                _ => Err(RuntimeError::new("unsupported statement in integer JIT")),
            }
        }

        fn emit_expr(&mut self, expr: &Expr) -> Result<IntValue<'ctx>, RuntimeError> {
            let i64_ty = self.context.i64_type();
            match &expr.kind {
                ExprKind::Literal(Literal::Int(v)) => Ok(i64_ty.const_int(*v as u64, true)),
                ExprKind::Literal(Literal::Bool(b)) => {
                    Ok(i64_ty.const_int(if *b { 1 } else { 0 }, false))
                }
                ExprKind::Ident(_) | ExprKind::Member { .. } => {
                    let ptr = self.lookup_alloca(expr)?;
                    let v = self
                        .builder
                        .build_load(i64_ty, ptr, "var")
                        .map_err(|e| RuntimeError::new(format!("LLVM load failed: {e}")))?;
                    Ok(v.into_int_value())
                }
                ExprKind::Assign { op, target, value } => {
                    let ptr = self.lookup_alloca(target)?;
                    let rhs = self.emit_expr(value)?;
                    let result = match op {
                        AssignOp::Assign => rhs,
                        _ => {
                            let lhs = self
                                .builder
                                .build_load(i64_ty, ptr, "lhs")
                                .map_err(|e| RuntimeError::new(format!("LLVM load failed: {e}")))?
                                .into_int_value();
                            let bin = match op {
                                AssignOp::AddAssign => BinaryOp::Add,
                                AssignOp::SubAssign => BinaryOp::Sub,
                                AssignOp::MulAssign => BinaryOp::Mul,
                                AssignOp::DivAssign => BinaryOp::Div,
                                AssignOp::ModAssign => BinaryOp::Mod,
                                AssignOp::ShlAssign => BinaryOp::Shl,
                                AssignOp::ShrAssign => BinaryOp::Shr,
                                AssignOp::Assign => unreachable!(),
                            };
                            self.emit_binop(bin, lhs, rhs)?
                        }
                    };
                    self.builder
                        .build_store(ptr, result)
                        .map_err(|e| RuntimeError::new(format!("LLVM store failed: {e}")))?;
                    Ok(result)
                }
                ExprKind::Binary { op, left, right } => {
                    let l = self.emit_expr(left)?;
                    let r = self.emit_expr(right)?;
                    self.emit_binop(*op, l, r)
                }
                ExprKind::Unary { op, expr: inner } => {
                    let v = self.emit_expr(inner)?;
                    match op {
                        UnaryOp::Plus => Ok(v),
                        UnaryOp::Minus => self
                            .builder
                            .build_int_neg(v, "neg")
                            .map_err(|e| RuntimeError::new(format!("LLVM neg failed: {e}"))),
                        UnaryOp::BitNot => self
                            .builder
                            .build_not(v, "bnot")
                            .map_err(|e| RuntimeError::new(format!("LLVM not failed: {e}"))),
                        UnaryOp::Not => {
                            let cmp = self
                                .builder
                                .build_int_compare(IntPredicate::EQ, v, i64_ty.const_zero(), "not")
                                .map_err(|e| RuntimeError::new(format!("LLVM icmp failed: {e}")))?;
                            self.builder
                                .build_int_z_extend(cmp, i64_ty, "zext")
                                .map_err(|e| RuntimeError::new(format!("LLVM zext failed: {e}")))
                        }
                        _ => Err(RuntimeError::new("unsupported unary op in integer JIT")),
                    }
                }
                _ => Err(RuntimeError::new("unsupported expression in integer JIT")),
            }
        }

        fn emit_binop(
            &mut self,
            op: BinaryOp,
            l: IntValue<'ctx>,
            r: IntValue<'ctx>,
        ) -> Result<IntValue<'ctx>, RuntimeError> {
            let i64_ty = self.context.i64_type();
            let b = self.builder;
            match op {
                BinaryOp::Add => b.build_int_add(l, r, "add"),
                BinaryOp::Sub => b.build_int_sub(l, r, "sub"),
                BinaryOp::Mul => b.build_int_mul(l, r, "mul"),
                BinaryOp::Div => b.build_int_signed_div(l, r, "sdiv"),
                BinaryOp::Mod => b.build_int_signed_rem(l, r, "srem"),
                BinaryOp::Shl => b.build_left_shift(l, r, "shl"),
                BinaryOp::Shr => b.build_right_shift(l, r, true, "ashr"),
                BinaryOp::Eq
                | BinaryOp::Ne
                | BinaryOp::Lt
                | BinaryOp::Le
                | BinaryOp::Gt
                | BinaryOp::Ge => {
                    let pred = match op {
                        BinaryOp::Eq => IntPredicate::EQ,
                        BinaryOp::Ne => IntPredicate::NE,
                        BinaryOp::Lt => IntPredicate::SLT,
                        BinaryOp::Le => IntPredicate::SLE,
                        BinaryOp::Gt => IntPredicate::SGT,
                        BinaryOp::Ge => IntPredicate::SGE,
                        _ => unreachable!(),
                    };
                    let cmp = b
                        .build_int_compare(pred, l, r, "cmp")
                        .map_err(|e| RuntimeError::new(format!("LLVM icmp failed: {e}")))?;
                    return b
                        .build_int_z_extend(cmp, i64_ty, "zext")
                        .map_err(|e| RuntimeError::new(format!("LLVM zext failed: {e}")));
                }
                _ => return Err(RuntimeError::new("unsupported binary op in integer JIT")),
            }
            .map_err(|e| RuntimeError::new(format!("LLVM binop failed: {e}")))
        }
    }

    fn extract_member(expr: &Expr) -> Option<String> {
        match &expr.kind {
            ExprKind::Ident(s) => Some(s.clone()),
            ExprKind::Member { target, field } => Some(format!("{}.{field}", extract_member(target)?)),
            _ => None,
        }
    }

    fn block_is_jit_eligible(block: &IrBlock) -> bool {
        if let Some(c) = &block.before_loop_condition {
            if !expr_is_jit_eligible(c) {
                return false;
            }
        }
        if let Some(c) = &block.after_loop_condition {
            if !expr_is_jit_eligible(c) {
                return false;
            }
        }
        block.body.iter().all(|s| match s {
            Stmt::Expr { expr, .. } => expr_is_jit_eligible(expr),
            Stmt::Empty(_) => true,
            _ => false,
        })
    }

    fn expr_is_jit_eligible(expr: &Expr) -> bool {
        match &expr.kind {
            ExprKind::Literal(Literal::Int(_) | Literal::Bool(_)) => true,
            ExprKind::Ident(n) => n != "stdout" && n != "endl",
            ExprKind::Member { .. } => true,
            ExprKind::Assign { target, value, .. } => {
                expr_is_jit_eligible(target) && expr_is_jit_eligible(value)
            }
            ExprKind::Binary { op, left, right } => {
                !matches!(
                    op,
                    BinaryOp::And | BinaryOp::Or | BinaryOp::StreamOut | BinaryOp::Pipe
                ) && expr_is_jit_eligible(left)
                    && expr_is_jit_eligible(right)
            }
            ExprKind::Unary { op, expr } => {
                !matches!(op, UnaryOp::PreInc | UnaryOp::PreDec) && expr_is_jit_eligible(expr)
            }
            _ => false,
        }
    }
}
