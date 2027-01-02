//! Sandboxed WebAssembly plugin runner powered by `wasmi`.
//!
//! Supports two invocation ABIs:
//! 1. **Protobuf ABI** (shared with gRPC `CallMessageRequest` / `CallMessageResponse`):
//!    When the Wasm module exports `memory`, `muton_alloc(i32) -> i32`, and
//!    `muton_call(req_ptr: i32, req_len: i32) -> i64` (packing `(resp_ptr << 32) | resp_len`),
//!    all muton `Value` types (strings, arrays, ints, floats, bools, null) are exchanged
//!    using the exact same Protobuf wire format as gRPC plugins.
//! 2. **Direct numeric export fallback**:
//!    Simple Wasm modules exporting `(func (export "add") (param i64 i64) (result i64))`
//!    can also be invoked directly without any Protobuf boilerplate.

use std::fs;
use std::path::Path;
use std::sync::Arc;

use prost::Message;
use wasmi::core::ValType;
use wasmi::{Engine as WasmEngine, Instance, Linker, Module, Store, Val};

use crate::executor::RuntimeError;
use crate::mesh::{proto_to_value, value_to_proto};
use crate::pb;
use crate::value::Value;

#[derive(Clone)]
pub struct WasmPlugin {
    engine: Arc<WasmEngine>,
    module: Arc<Module>,
}

impl std::fmt::Debug for WasmPlugin {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("WasmPlugin").finish()
    }
}

impl WasmPlugin {
    /// Compile a Wasm plugin from raw `.wasm` bytes.
    pub fn from_bytes(bytes: &[u8]) -> Result<Self, String> {
        let engine = WasmEngine::default();
        let module = Module::new(&engine, bytes)
            .map_err(|e| format!("failed to compile Wasm module: {e}"))?;
        Ok(Self {
            engine: Arc::new(engine),
            module: Arc::new(module),
        })
    }

    /// Load and compile a Wasm plugin from a `.wasm` file path.
    pub fn from_file(path: impl AsRef<Path>) -> Result<Self, String> {
        let path = path.as_ref();
        let bytes = fs::read(path)
            .map_err(|e| format!("failed to read Wasm plugin '{}': {e}", path.display()))?;
        Self::from_bytes(&bytes)
    }

    /// Invoke a Wasm plugin function using Protobuf ABI (if exported) or direct numeric export.
    pub fn call(
        &self,
        engine_id: &str,
        target_path: &str,
        func_name: &str,
        args: &[Value],
    ) -> Result<Value, RuntimeError> {
        let mut store = Store::new(&self.engine, ());
        let linker = Linker::new(&self.engine);
        let instance = linker
            .instantiate(&mut store, &self.module)
            .map_err(|e| RuntimeError::new(format!("Wasm instantiate failed: {e}")))?
            .start(&mut store)
            .map_err(|e| RuntimeError::new(format!("Wasm start trap: {e}")))?;

        if let Some(res) =
            try_call_protobuf_abi(&mut store, &instance, engine_id, target_path, func_name, args)?
        {
            return Ok(res);
        }

        call_direct_export(&mut store, &instance, func_name, args)
    }
}

fn try_call_protobuf_abi(
    store: &mut Store<()>,
    instance: &Instance,
    engine_id: &str,
    target_path: &str,
    selector: &str,
    args: &[Value],
) -> Result<Option<Value>, RuntimeError> {
    let Some(memory) = instance.get_memory(&*store, "memory") else {
        return Ok(None);
    };
    let Ok(alloc_fn) = instance.get_typed_func::<i32, i32>(&*store, "muton_alloc") else {
        return Ok(None);
    };
    let Ok(call_fn) = instance.get_typed_func::<(i32, i32), i64>(&*store, "muton_call") else {
        return Ok(None);
    };

    let req = pb::CallMessageRequest {
        sender_engine_id: engine_id.to_string(),
        target_path: target_path.to_string(),
        selector: selector.to_string(),
        args: args.iter().map(|a| value_to_proto(&a.to_visible())).collect(),
    };
    let req_bytes = req.encode_to_vec();
    let req_len = req_bytes.len() as i32;

    let req_ptr = alloc_fn
        .call(&mut *store, req_len)
        .map_err(|e| RuntimeError::new(format!("Wasm trap in 'muton_alloc': {e}")))?;

    memory
        .write(&mut *store, req_ptr as usize, &req_bytes)
        .map_err(|e| RuntimeError::new(format!("Wasm memory write failed: {e}")))?;

    let packed = call_fn
        .call(&mut *store, (req_ptr, req_len))
        .map_err(|e| RuntimeError::new(format!("Wasm trap in 'muton_call' ({selector}): {e}")))?;

    let packed_u64 = packed as u64;
    let resp_ptr = (packed_u64 >> 32) as usize;
    let resp_len = (packed_u64 & 0xFFFF_FFFF) as usize;

    let mut resp_bytes = vec![0u8; resp_len];
    memory
        .read(&*store, resp_ptr, &mut resp_bytes)
        .map_err(|e| RuntimeError::new(format!("Wasm memory read failed: {e}")))?;

    let resp = pb::CallMessageResponse::decode(resp_bytes.as_slice())
        .map_err(|e| RuntimeError::new(format!("Wasm Protobuf decode failed: {e}")))?;

    if resp.ok {
        resp.result
            .as_ref()
            .map_or(Ok(Value::Void), proto_to_value)
            .map(Some)
            .map_err(RuntimeError::new)
    } else {
        Err(RuntimeError::new(resp.error))
    }
}

fn call_direct_export(
    store: &mut Store<()>,
    instance: &Instance,
    func_name: &str,
    args: &[Value],
) -> Result<Value, RuntimeError> {
    let func = instance.get_func(&*store, func_name).ok_or_else(|| {
        RuntimeError::new(format!(
            "Wasm plugin does not export function '{func_name}'"
        ))
    })?;

    let func_ty = func.ty(&*store);
    let param_tys = func_ty.params();
    if args.len() != param_tys.len() {
        return Err(RuntimeError::new(format!(
            "Wasm func '{func_name}' expected {} argument(s), got {}",
            param_tys.len(),
            args.len()
        )));
    }

    let mut wasm_params = Vec::with_capacity(args.len());
    for (idx, (val, ty)) in args.iter().zip(param_tys.iter()).enumerate() {
        wasm_params.push(value_to_wasm(func_name, idx, val, *ty)?);
    }

    let mut wasm_results: Vec<Val> = func_ty
        .results()
        .iter()
        .map(|ty| default_val(*ty))
        .collect();

    func.call(store, &wasm_params, &mut wasm_results)
        .map_err(|e| RuntimeError::new(format!("Wasm trap in '{func_name}': {e}")))?;

    match wasm_results.len() {
        0 => Ok(Value::Void),
        1 => wasm_to_value(&wasm_results[0]),
        _ => {
            let mut out = Vec::with_capacity(wasm_results.len());
            for r in &wasm_results {
                out.push(wasm_to_value(r)?);
            }
            Ok(Value::array(out))
        }
    }
}

fn default_val(ty: ValType) -> Val {
    match ty {
        ValType::I32 => Val::I32(0),
        ValType::I64 => Val::I64(0),
        ValType::F32 => Val::F32(0.0f32.into()),
        ValType::F64 => Val::F64(0.0f64.into()),
        _ => Val::I32(0),
    }
}

fn value_to_wasm(
    func_name: &str,
    idx: usize,
    val: &Value,
    ty: ValType,
) -> Result<Val, RuntimeError> {
    match (ty, val) {
        (ValType::I32, Value::Int(n)) => Ok(Val::I32(*n as i32)),
        (ValType::I32, Value::Byte(b)) => Ok(Val::I32(i32::from(*b))),
        (ValType::I32, Value::Bool(b)) => Ok(Val::I32(if *b { 1 } else { 0 })),
        (ValType::I64, Value::Int(n)) => Ok(Val::I64(*n)),
        (ValType::I64, Value::Byte(b)) => Ok(Val::I64(i64::from(*b))),
        (ValType::I64, Value::Bool(b)) => Ok(Val::I64(if *b { 1 } else { 0 })),
        (ValType::F32, Value::Float(f)) => Ok(Val::F32((*f as f32).into())),
        (ValType::F32, Value::Int(n)) => Ok(Val::F32((*n as f32).into())),
        (ValType::F64, Value::Float(f)) => Ok(Val::F64((*f).into())),
        (ValType::F64, Value::Int(n)) => Ok(Val::F64((*n as f64).into())),
        _ => Err(RuntimeError::new(format!(
            "Wasm func '{func_name}': argument {} cannot convert {val:?} to {ty:?}",
            idx + 1
        ))),
    }
}

fn wasm_to_value(val: &Val) -> Result<Value, RuntimeError> {
    match val {
        Val::I32(n) => Ok(Value::Int(*n as i64)),
        Val::I64(n) => Ok(Value::Int(*n)),
        Val::F32(f) => Ok(Value::Float(f.to_float() as f64)),
        Val::F64(f) => Ok(Value::Float(f.to_float())),
        other => Err(RuntimeError::new(format!(
            "unsupported Wasm return value: {other:?}"
        ))),
    }
}
