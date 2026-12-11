//! `cargo xtask spec-shapes`: the response shapes that `FakeJira` must
//! match.
//!
//! The task downloads the Jira Cloud REST v3 `OpenAPI` spec. It keeps the
//! property names and the JSON types of the response schemas in
//! [`SCHEMAS`], with no descriptions and no examples. It writes
//! `crates/autumn-jira-fake/tests/fixtures/schemas.json`, then fails when
//! the file changed. The test `fake_replies_match_the_spec_shapes` reads
//! the file. A weekly CI run does this check.

use std::collections::BTreeMap;
use std::path::Path;

use smop::prelude::*;
use smop::serde_json::{Map, Value, json};

/// The spec.
const SPEC_URL: &str = "https://developer.atlassian.com/cloud/jira/platform/swagger-v3.v3.json";

/// The fixture.
pub const FIXTURE: &str = "crates/autumn-jira-fake/tests/fixtures/schemas.json";

/// The response schemas of the endpoints that `FakeJira` serves, and the
/// schemas that they refer to. Keep the list sorted.
const SCHEMAS: &[&str] = &[
    "AvatarUrlsBean",
    "Comment",
    "CreatedIssue",
    "EntityProperty",
    "ErrorCollection",
    "IssueBean",
    "IssueTransition",
    "IssueTypeDetails",
    "IssueTypeIssueCreateMetadata",
    "JQLCountResultsBean",
    "NestedResponse",
    "PageBeanProject",
    "PageOfComments",
    "PageOfCreateMetaIssueTypes",
    "Project",
    "SearchAndReconcileResults",
    "ServerInformation",
    "StatusCategory",
    "StatusDetails",
    "Transitions",
    "User",
    "UserDetails",
    "Visibility",
];

const REF_PREFIX: &str = "#/components/schemas/";

/// The schema name that a property refers to.
fn ref_name(prop: &Value) -> Option<&str> {
    fn strip(r: &Value) -> Option<&str> {
        r.as_str()?.get(REF_PREFIX.len()..)
    }
    if let Some(r) = prop.get("$ref") {
        return strip(r);
    }
    for key in ["allOf", "oneOf", "anyOf"] {
        if let Some([only]) = prop.get(key).and_then(Value::as_array).map(Vec::as_slice)
            && let Some(r) = only.get("$ref")
        {
            return strip(r);
        }
    }
    None
}

/// The JSON type of a schema object.
fn schema_type(schema: &Value) -> Value {
    if let Some(t) = schema.get("type") {
        return t.clone();
    }
    if schema.get("properties").is_some() || schema.get("additionalProperties").is_some() {
        return json!("object");
    }
    json!("any")
}

/// The type entry of one property: type, ref, items.
fn shape(prop: &Value, schemas: &Map<String, Value>) -> Value {
    let empty = Value::Object(Map::new());
    let name = ref_name(prop);
    let mut entry = Map::new();
    if let Some(name) = name {
        entry.insert(
            "type".into(),
            schema_type(schemas.get(name).unwrap_or(&empty)),
        );
        if SCHEMAS.contains(&name) {
            entry.insert("ref".into(), json!(name));
        }
    } else {
        entry.insert("type".into(), schema_type(prop));
    }
    if entry.get("type") == Some(&json!("array")) {
        let items = prop
            .get("items")
            .or_else(|| name.and_then(|name| schemas.get(name)?.get("items")));
        if let Some(items) = items.filter(|items| items.is_object()) {
            entry.insert("items".into(), shape(items, schemas));
        }
    }
    if prop.get("nullable").is_some_and(truthy) {
        entry.insert("nullable".into(), json!(true));
    }
    Value::Object(entry)
}

/// Python truth of a JSON value.
fn truthy(value: &Value) -> bool {
    match value {
        Value::Null => false,
        Value::Bool(b) => *b,
        Value::Number(n) => n.as_f64() != Some(0.0),
        Value::String(s) => !s.is_empty(),
        Value::Array(a) => !a.is_empty(),
        Value::Object(o) => !o.is_empty(),
    }
}

/// The fixture object for a parsed spec.
pub fn extract(spec: &Value) -> Result<Value> {
    let schemas = spec["components"]["schemas"]
        .as_object()
        .context("the spec has no components.schemas")?;
    let mut out = BTreeMap::new();
    for name in SCHEMAS {
        let schema = schemas
            .get(*name)
            .with_context(|| format!("the spec has no schema {name}"))?;
        let props: BTreeMap<&String, Value> = schema
            .get("properties")
            .and_then(Value::as_object)
            .into_iter()
            .flatten()
            .map(|(key, prop)| (key, shape(prop, schemas)))
            .collect();
        out.insert(*name, props);
    }
    Ok(json!({
        "generator": "cargo xtask spec-shapes",
        "source": "Jira Cloud REST v3 OpenAPI spec (swagger-v3.v3.json)",
        "schemas": out,
    }))
}

/// Downloads the spec, writes the fixture and fails on a change.
pub fn run(root: &Path) -> Result<()> {
    let work = fs::temp_dir()?;
    let spec_file = work.path().join("swagger-v3.json");
    sh::cmd("curl")
        .args(["-fsSL", "--retry", "4", "-o"])
        .arg(&spec_file)
        .arg(SPEC_URL)
        .echo()
        .run()?;
    let spec: Value = fs::read_json(&spec_file)?;
    let text = smop::serde_json::to_string_pretty(&extract(&spec)?)?;
    fs::write_string(root.join(FIXTURE), format!("{text}\n"))?;
    sh::cmd("git")
        .args(["diff", "--exit-code", FIXTURE])
        .dir(root)
        .echo()
        .run()
        .context("the Jira spec shapes changed: review the diff and commit it")?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_ref_keeps_the_target_type_and_a_known_name() {
        let spec = json!({"components": {"schemas": {
            "Comment": {"properties": {
                "author": {"allOf": [{"$ref": "#/components/schemas/UserDetails"}]},
                "id": {"type": "string", "description": "dropped"},
                "list": {"type": "array", "items": {"$ref": "#/components/schemas/Other"}},
                "maybe": {"type": "integer", "nullable": true},
            }},
            "UserDetails": {"properties": {}},
            "Other": {"type": "string"},
        }}});
        let schemas = spec["components"]["schemas"].as_object().expect("schemas");
        let comment = &spec["components"]["schemas"]["Comment"]["properties"];
        assert_eq!(
            shape(&comment["author"], schemas),
            json!({"type": "object", "ref": "UserDetails"})
        );
        assert_eq!(shape(&comment["id"], schemas), json!({"type": "string"}));
        assert_eq!(
            shape(&comment["list"], schemas),
            json!({"type": "array", "items": {"type": "string"}})
        );
        assert_eq!(
            shape(&comment["maybe"], schemas),
            json!({"type": "integer", "nullable": true})
        );
    }

    #[test]
    fn a_missing_schema_is_an_error() {
        let spec = json!({"components": {"schemas": {}}});
        assert!(extract(&spec).is_err());
    }

    #[test]
    fn the_fixture_has_each_schema() {
        let root = Path::new(env!("CARGO_MANIFEST_DIR")).join("..");
        let fixture: Value = fs::read_json(root.join(FIXTURE)).expect("the fixture");
        for name in SCHEMAS {
            assert!(fixture["schemas"].get(*name).is_some(), "{name}");
        }
    }
}
