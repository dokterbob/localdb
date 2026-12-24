//! The `outputSchema` a tool advertises, generated from its result struct.
//!
//! Clients put these schemas in a model's context, so what `schemars` repeats
//! or adds for deserialization is removed here. None of it changes which
//! results a schema accepts.

use std::{any::Any, sync::Arc};

use rmcp::{handler::server::tool::schema_for_output, model::JsonObject};
use schemars::{transform::transform_subschemas, JsonSchema, Schema};
use serde_json::{json, Value};

use localdb_core::{
    citation::{Citation, CitationOccurrence},
    metadata::DublinCoreMetadata,
};

/// The compact output schema of `T`.
pub(crate) fn output_schema<T: JsonSchema + Any>() -> Arc<JsonObject> {
    let mut schema = without_defaults::<T>();
    if let Some(Value::Object(defs)) = schema.get_mut("$defs") {
        share_dublin_core(defs);
        drop_repeated_descriptions(defs);
    }
    Arc::new(schema)
}

/// The schema of `T` without `default` annotations, which say what a reader
/// assumes for a missing field and so describe input only.
fn without_defaults<T: JsonSchema + Any>() -> JsonObject {
    fn drop_default(schema: &mut Schema) {
        if let Some(object) = schema.as_object_mut() {
            object.retain(|keyword, _| keyword != "default");
        }
        transform_subschemas(&mut drop_default, schema);
    }
    let mut schema = Schema::from((*schema_for_output::<T>()).clone());
    drop_default(&mut schema);
    std::mem::take(schema.ensure_object())
}

/// Define the Dublin Core properties once and refer to them from every
/// definition they are flattened into.
fn share_dublin_core(defs: &mut JsonObject) {
    let mut dublin_core = without_defaults::<DublinCoreMetadata>();
    dublin_core.retain(|keyword, _| keyword != "$schema");
    let name = DublinCoreMetadata::schema_name();
    let mut shared = false;
    for definition in defs.values_mut().filter_map(Value::as_object_mut) {
        if includes(definition, &dublin_core) {
            exclude(definition, &dublin_core);
            definition.insert(
                "allOf".to_string(),
                json!([{ "$ref": format!("#/$defs/{name}") }]),
            );
            shared = true;
        }
    }
    if shared {
        defs.insert(name.into_owned(), Value::Object(dublin_core));
    }
}

/// Whether `schema` declares and requires everything `part` does, identically.
fn includes(schema: &JsonObject, part: &JsonObject) -> bool {
    let (Some(properties), Some(required)) = (
        schema.get("properties").and_then(Value::as_object),
        schema.get("required").and_then(Value::as_array),
    ) else {
        return false;
    };
    let mut part_properties = part["properties"].as_object().into_iter().flatten();
    let mut part_required = part["required"].as_array().into_iter().flatten();
    part_properties.all(|(name, property)| properties.get(name) == Some(property))
        && part_required.all(|name| required.contains(name))
}

/// Remove the properties of `part` from `schema`.
fn exclude(schema: &mut JsonObject, part: &JsonObject) {
    let is_shared = |name: &str| part["properties"].get(name).is_some();
    if let Some(Value::Object(properties)) = schema.get_mut("properties") {
        properties.retain(|name, _| !is_shared(name));
    }
    if let Some(Value::Array(required)) = schema.get_mut("required") {
        required.retain(|name| !name.as_str().is_some_and(is_shared));
    }
}

/// Describe the properties an occurrence shares with a citation only on the
/// citation.
fn drop_repeated_descriptions(defs: &mut JsonObject) {
    let Some(citation) = defs.get(Citation::schema_name().as_ref()).cloned() else {
        return;
    };
    let occurrence = defs.get_mut(CitationOccurrence::schema_name().as_ref());
    let properties = occurrence.and_then(|o| o["properties"].as_object_mut());
    for (name, property) in properties.into_iter().flatten() {
        let described = &citation["properties"][name]["description"];
        if let Some(property) = property.as_object_mut() {
            property.retain(|keyword, value| keyword != "description" || value != described);
        }
    }
}

#[cfg(test)]
mod tests;
