//! The emitted form of resource metadata: the fields that carry a value.
//!
//! Result types attach [`serialize_emitted`] to their `metadata` field, so
//! every surface writes the same form. The `Serialize` impls of the metadata
//! types themselves write the full form, which is what the store persists and
//! `ids::compute_metadata_hash` hashes. See specs/02-domain-model.md §7.

use schemars::Schema;
use serde::{ser::Error, Serialize, Serializer};
use serde_json::Value;

/// Serialize `metadata` (a `Metadata`, or an `Option` of one) without the
/// fields that have no value. For use as `#[serde(serialize_with = "…")]`.
///
/// `null`, empty lists and empty objects are left out, at every depth of
/// nested objects. Scalars are kept whatever their value, and a non-empty list
/// is kept whole.
pub fn serialize_emitted<T, S>(metadata: &T, serializer: S) -> Result<S::Ok, S::Error>
where
    T: Serialize,
    S: Serializer,
{
    let mut value = serde_json::to_value(metadata).map_err(S::Error::custom)?;
    omit_absent(&mut value);
    value.serialize(serializer)
}

/// Remove the fields of `value` that hold nothing, innermost first, so an
/// object left empty is removed too.
fn omit_absent(value: &mut Value) {
    if let Value::Object(fields) = value {
        fields.retain(|_, field| {
            omit_absent(field);
            !is_absent(field)
        });
    }
}

fn is_absent(value: &Value) -> bool {
    match value {
        Value::Null => true,
        Value::Array(items) => items.is_empty(),
        Value::Object(fields) => fields.is_empty(),
        Value::Bool(_) | Value::Number(_) | Value::String(_) => false,
    }
}

/// Schema transform for the metadata types: any of their fields may be left
/// out of the emitted form. Each field keeps its type, including `null`, so
/// the full form is valid as well.
pub(super) fn require_no_field(schema: &mut Schema) {
    schema.remove("required");
}

#[cfg(test)]
mod tests;
