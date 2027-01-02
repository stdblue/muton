use std::fmt;
use std::sync::Arc;

/// Runtime value.
///
/// Strings, arrays and bytes are held behind `Arc` and shared between copies
/// (value-level copy-on-write, v0.2.3). Cloning a `Value` is O(1) for them.
/// The only way to change shared contents is `Arc::make_mut`, which copies the
/// contents first when anything else (another variable, a block snapshot, a
/// `try` rollback snapshot, the history) still holds them. Value semantics
/// (no reference aliasing) is therefore kept by construction.
#[derive(Clone, PartialEq)]
pub enum Value {
    Int(i64),
    Float(f64),
    String(Arc<String>),
    Bool(bool),
    Array(Arc<Vec<Value>>),
    /// A single `byte`, 0 to 255 (ADR-028).
    Byte(u8),
    /// `byte[]`, one byte of memory per element (ADR-028).
    Bytes(Arc<Vec<u8>>),
    /// Internal-only unit/void result for statements and functions with no return value.
    /// Not a user-visible core type or literal (ADR-011).
    Void,
}

/// Text of a stored string as scripts see it.
///
/// `muton.json` marks an object kept inside an array (and an empty object) with
/// `JSON_OBJ_SENTINEL_PREFIX` so that `to_json` can tell it from a plain string.
/// The mark is storage-only: everything that reads the text goes through here
/// and sees only the JSON text. Copying, `:serialize`, state files and the mesh
/// keep the mark.
pub fn visible_text(s: &str) -> &str {
    s.strip_prefix(crate::native::JSON_OBJ_SENTINEL_PREFIX)
        .unwrap_or(s)
}

/// Deepest allowed nesting of arrays in a value, and of arrays/objects in JSON and serialized text.
/// Reading, printing, comparing and freeing a value recurse once per level, so without a limit a
/// deep value overflows the stack and aborts the whole engine.
pub const MAX_VALUE_NESTING: usize = 1_000;

/// Message of the "too deep" error; `RuntimeError::from_codec` turns it into `value.too_deep`.
pub const TOO_DEEP: &str = "nesting is too deep (limit: 1000 levels)";

/// Nesting of the array `items` (an array of scalars is 1), or `None` above `MAX_VALUE_NESTING`.
/// Shared arrays are measured once.
pub fn array_nesting(items: &[Value]) -> Option<usize> {
    fn measure(
        items: &[Value],
        left: usize,
        seen: &mut std::collections::HashMap<*const Vec<Value>, usize>,
    ) -> Option<usize> {
        let left = left.checked_sub(1)?;
        let mut deepest = 0;
        for item in items {
            if let Value::Array(inner) = item {
                let key = Arc::as_ptr(inner);
                let depth = match seen.get(&key) {
                    Some(d) => *d,
                    None => {
                        let d = measure(inner, left, seen)?;
                        seen.insert(key, d);
                        d
                    }
                };
                deepest = deepest.max(depth);
            }
        }
        (deepest <= left).then_some(deepest + 1)
    }
    measure(items, MAX_VALUE_NESTING, &mut std::collections::HashMap::new())
}

/// Shown in error messages. Bytes can be a whole file, so only the first ones are printed.
impl fmt::Debug for Value {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Value::Int(v) => f.debug_tuple("Int").field(v).finish(),
            Value::Float(v) => f.debug_tuple("Float").field(v).finish(),
            Value::String(v) => f.debug_tuple("String").field(v).finish(),
            Value::Bool(v) => f.debug_tuple("Bool").field(v).finish(),
            Value::Array(v) => f.debug_tuple("Array").field(v).finish(),
            Value::Byte(v) => f.debug_tuple("Byte").field(v).finish(),
            Value::Bytes(v) => {
                write!(f, "Bytes({} bytes: {}", v.len(), to_hex(&v[..v.len().min(16)]))?;
                f.write_str(if v.len() > 16 { "...)" } else { ")" })
            }
            Value::Void => f.write_str("Void"),
        }
    }
}

pub fn to_hex(bytes: &[u8]) -> String {
    use fmt::Write;
    bytes.iter().fold(String::with_capacity(bytes.len() * 2), |mut out, b| {
        write!(out, "{b:02x}").expect("writing to a String never fails");
        out
    })
}

pub fn from_hex(hex: &str) -> Result<Vec<u8>, String> {
    let digit = |b: u8| (b as char).to_digit(16).map(|d| d as u8);
    if hex.len() % 2 != 0 {
        return Err("odd number of hex digits".to_string());
    }
    hex.as_bytes()
        .chunks(2)
        .enumerate()
        .map(|(i, pair)| match (digit(pair[0]), digit(pair[1])) {
            (Some(high), Some(low)) => Ok(high << 4 | low),
            _ => Err(format!("not a hex digit at position {}", i * 2 + 1)),
        })
        .collect()
}

/// Why a `:type` conversion failed.
#[derive(Debug, Clone, PartialEq)]
pub struct CastError {
    /// Error code of the language.
    pub code: &'static str,
    pub message: String,
}

impl From<String> for CastError {
    fn from(message: String) -> Self {
        CastError { code: "type.mismatch", message }
    }
}

impl Value {
    /// Copy of this value with every string replaced by its visible text
    /// (for arguments handed to plugins, which do not know the JSON mark).
    pub fn to_visible(&self) -> Value {
        match self {
            Value::String(s) if visible_text(s).len() != s.len() => Value::str(visible_text(s)),
            Value::Array(items) => Value::array(items.iter().map(Value::to_visible).collect()),
            other => other.clone(),
        }
    }

    /// Build a string value.
    pub fn str(s: impl Into<String>) -> Value {
        Value::String(Arc::new(s.into()))
    }

    /// Build an array value.
    pub fn array(items: Vec<Value>) -> Value {
        Value::Array(Arc::new(items))
    }

    /// Build a `byte[]` value.
    pub fn bytes(items: Vec<u8>) -> Value {
        Value::Bytes(Arc::new(items))
    }

    /// Elements of an `array` or a `byte[]`.
    pub fn elements(&self) -> Option<Arc<Vec<Value>>> {
        match self {
            Value::Array(items) => Some(Arc::clone(items)),
            Value::Bytes(items) => Some(Arc::new(items.iter().map(|b| Value::Byte(*b)).collect())),
            _ => None,
        }
    }

    /// Number of elements of an `array` or a `byte[]`.
    pub fn element_count(&self) -> Option<usize> {
        match self {
            Value::Array(items) => Some(items.len()),
            Value::Bytes(items) => Some(items.len()),
            _ => None,
        }
    }

    /// Element `index` of an `array` or a `byte[]`.
    pub fn element(&self, index: usize) -> Option<Value> {
        match self {
            Value::Array(items) => items.get(index).cloned(),
            Value::Bytes(items) => items.get(index).map(|b| Value::Byte(*b)),
            _ => None,
        }
    }

    /// Whether the value is or holds a `byte` or `byte[]`, which versions before 0.4.1 do not know.
    pub fn has_bytes(&self) -> bool {
        match self {
            Value::Byte(_) | Value::Bytes(_) => true,
            Value::Array(items) => items.iter().any(Value::has_bytes),
            _ => false,
        }
    }

    pub fn is_truthy(&self) -> bool {
        match self {
            Value::Bool(b) => *b,
            Value::Int(n) => *n != 0,
            Value::Float(f) => *f != 0.0,
            Value::String(s) => !s.is_empty(),
            Value::Array(a) => !a.is_empty(),
            Value::Byte(b) => *b != 0,
            Value::Bytes(b) => !b.is_empty(),
            Value::Void => false,
        }
    }

    /// Conversion written as `value:type`.
    pub fn cast_to(&self, type_name: &str) -> Result<Value, CastError> {
        match type_name {
            "byte" => self.cast_to_byte().map(Value::Byte),
            "byte[]" | "bytes" => match self {
                Value::Bytes(_) => Ok(self.clone()),
                Value::Array(items) => items
                    .iter()
                    .enumerate()
                    .map(|(i, item)| {
                        item.cast_to_byte().map_err(|e| CastError {
                            message: format!("element [{i}]: {}", e.message),
                            ..e
                        })
                    })
                    .collect::<Result<Vec<u8>, _>>()
                    .map(Value::bytes),
                Value::String(_) => Err(CastError::from(
                    "cannot convert string to byte[] without an encoding (use muton.bytes:from_utf8)"
                        .to_string(),
                )),
                other => Err(format!("cannot convert {other:?} to byte[]").into()),
            },
            _ => self.cast_to_core(type_name).map_err(CastError::from),
        }
    }

    fn cast_to_byte(&self) -> Result<u8, CastError> {
        let out_of_range = || CastError {
            code: "value.out_of_range",
            message: format!("{self} does not fit in a byte (0 to 255)"),
        };
        match self {
            Value::Byte(b) => Ok(*b),
            Value::Int(n) => u8::try_from(*n).map_err(|_| out_of_range()),
            Value::Float(f) if f.is_finite() && f.fract() != 0.0 => Err(format!(
                "cannot convert float {f} to byte without precision loss (use muton.math:floor/trunc/round first)"
            )
            .into()),
            Value::Float(f) if (0.0..=255.0).contains(f) => Ok(*f as u8),
            Value::Float(_) => Err(out_of_range()),
            Value::String(_) => Err(CastError::from(
                "cannot convert string to byte (use ':integer' for digits, muton.bytes:from_utf8 for text)"
                    .to_string(),
            )),
            other => Err(format!("cannot convert {other:?} to byte").into()),
        }
    }

    fn cast_to_core(&self, type_name: &str) -> Result<Value, String> {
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
                Value::Byte(b) => Ok(Value::Int(i64::from(*b))),
                Value::String(s) => visible_text(s)
                    .parse::<i64>()
                    .map(Value::Int)
                    .map_err(|e| format!("cannot convert string '{}' to integer: {e}", visible_text(s))),
                other => Err(format!("cannot cast {other:?} to integer")),
            },
            "float" => match self {
                Value::Float(v) => Ok(Value::Float(*v)),
                Value::Int(v) => Ok(Value::Float(*v as f64)),
                Value::Bool(b) => Ok(Value::Float(if *b { 1.0 } else { 0.0 })),
                Value::Byte(b) => Ok(Value::Float(f64::from(*b))),
                Value::String(s) => visible_text(s)
                    .parse::<f64>()
                    .map(Value::Float)
                    .map_err(|e| format!("cannot convert string '{}' to float: {e}", visible_text(s))),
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
                        "cannot convert string '{}' to bool (expected \"true\" or \"false\")",
                        visible_text(s)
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
            Value::String(s) => write!(f, "{}", visible_text(s)),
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
            Value::Byte(v) => write!(f, "{v}"),
            // Same as an array of numbers.
            Value::Bytes(items) => write!(f, "{items:?}"),
            Value::Void => write!(f, ""),
        }
    }
}
