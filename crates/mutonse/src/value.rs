use std::fmt;
use std::sync::Arc;

/// Runtime value.
///
/// Strings and arrays are held behind `Arc` and shared between copies
/// (value-level copy-on-write, v0.2.3). Cloning a `Value` is O(1) for them.
/// The only way to change shared contents is `Arc::make_mut`, which copies the
/// contents first when anything else (another variable, a block snapshot, a
/// `try` rollback snapshot, the history) still holds them. Value semantics
/// (no reference aliasing) is therefore kept by construction.
#[derive(Debug, Clone, PartialEq)]
pub enum Value {
    Int(i64),
    Float(f64),
    String(Arc<String>),
    Bool(bool),
    Array(Arc<Vec<Value>>),
    /// Internal-only unit/void result for statements and functions with no return value.
    /// Not a user-visible core type or literal (ADR-011).
    Void,
}

impl Value {
    /// Build a string value.
    pub fn str(s: impl Into<String>) -> Value {
        Value::String(Arc::new(s.into()))
    }

    /// Build an array value.
    pub fn array(items: Vec<Value>) -> Value {
        Value::Array(Arc::new(items))
    }

    pub fn is_truthy(&self) -> bool {
        match self {
            Value::Bool(b) => *b,
            Value::Int(n) => *n != 0,
            Value::Float(f) => *f != 0.0,
            Value::String(s) => !s.is_empty(),
            Value::Array(a) => !a.is_empty(),
            Value::Void => false,
        }
    }

    pub fn cast_to(&self, type_name: &str) -> Result<Value, String> {
        match type_name {
            "integer" => match self {
                Value::Int(v) => Ok(Value::Int(*v)),
                Value::Float(v) => {
                    if v.is_finite()
                        && v.fract() == 0.0
                        && *v >= (i64::MIN as f64)
                        && *v < (i64::MAX as f64)
                    {
                        Ok(Value::Int(*v as i64))
                    } else {
                        Err(format!(
                            "cannot convert float {v} to integer without precision loss (use muton.math:floor/trunc/round first)"
                        ))
                    }
                }
                Value::Bool(b) => Ok(Value::Int(if *b { 1 } else { 0 })),
                Value::String(s) => s
                    .parse::<i64>()
                    .map(Value::Int)
                    .map_err(|e| format!("cannot convert string '{s}' to integer: {e}")),
                other => Err(format!("cannot cast {other:?} to integer")),
            },
            "float" => match self {
                Value::Float(v) => Ok(Value::Float(*v)),
                Value::Int(v) => Ok(Value::Float(*v as f64)),
                Value::Bool(b) => Ok(Value::Float(if *b { 1.0 } else { 0.0 })),
                Value::String(s) => s
                    .parse::<f64>()
                    .map(Value::Float)
                    .map_err(|e| format!("cannot convert string '{s}' to float: {e}")),
                other => Err(format!("cannot cast {other:?} to float")),
            },
            "string" => match self {
                Value::Void => Err("cannot convert void to string".to_string()),
                other => Ok(Value::str(other.to_string())),
            },
            "bool" => match self {
                Value::Bool(b) => Ok(Value::Bool(*b)),
                Value::String(s) => match s.as_str() {
                    "true" => Ok(Value::Bool(true)),
                    "false" => Ok(Value::Bool(false)),
                    _ => Err(format!(
                        "cannot convert string '{s}' to bool (expected \"true\" or \"false\")"
                    )),
                },
                Value::Void => Err("cannot convert void to bool".to_string()),
                other => Ok(Value::Bool(other.is_truthy())),
            },
            other => Err(format!("unsupported cast target type '{other}'")),
        }
    }
}

impl fmt::Display for Value {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Value::Int(v) => write!(f, "{v}"),
            Value::Float(v) => write!(f, "{v}"),
            Value::String(s) => write!(f, "{s}"),
            Value::Bool(b) => write!(f, "{b}"),
            Value::Array(elems) => {
                write!(f, "[")?;
                for (i, e) in elems.iter().enumerate() {
                    if i > 0 {
                        write!(f, ", ")?;
                    }
                    write!(f, "{e}")?;
                }
                write!(f, "]")
            }
            Value::Void => write!(f, ""),
        }
    }
}
