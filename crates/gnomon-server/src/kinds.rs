//! `gnomon kinds export` (ADR-0016): the JSON Schema of every Kind a
//! deployment registered, so that a consumer runs its own generator in its
//! build. The same schemas are the `kind_schemas` operation of the HTTP API
//! and of both bindings.

use std::path::{Path, PathBuf};

use gnomon::api::{self, ApiError, KindSchemasRequest, KindSchemasResponse};
use gnomon::{Store, TenantId};
use serde_json::{Map, Value, json};

/// The schemas of the Kinds `tenant` registered, read as an ordinary user of
/// that Tenant with no Scope: the registry is the Tenant's, and reading it
/// needs no Scope. `None` is the default Tenant of a single-tenant
/// deployment.
pub async fn read(
    store: &Store,
    tenant: Option<TenantId>,
) -> Result<KindSchemasResponse, ApiError> {
    let mut claims = Map::new();
    claims.insert("role".into(), json!("authenticated"));
    if let Some(tenant) = tenant {
        claims.insert(
            "app_metadata".into(),
            json!({ "tenant_id": tenant.0.to_string() }),
        );
    }
    let caller = store.as_user(claims);
    let request = KindSchemasRequest {
        tenant: tenant.map(|t| t.0),
    };
    api::kind_schemas(&caller, &request).await
}

/// One JSON object that holds every schema under its Kind's name, for
/// standard output.
pub fn document(schemas: &KindSchemasResponse) -> Value {
    Value::Object(
        schemas
            .kinds
            .iter()
            .map(|kind| (kind.name.clone(), kind.schema.clone()))
            .collect(),
    )
}

/// Writes each schema to `<directory>/<kind>.schema.json`, creating the
/// directory, and returns the files in Kind order. A Kind's name is a letter
/// followed by letters, digits and underscores, so it is a safe file name.
pub fn write_files(
    schemas: &KindSchemasResponse,
    directory: &Path,
) -> std::io::Result<Vec<PathBuf>> {
    std::fs::create_dir_all(directory)?;
    schemas
        .kinds
        .iter()
        .map(|kind| {
            let file = directory.join(format!("{}.schema.json", kind.name));
            let text = serde_json::to_string_pretty(&kind.schema).expect("a JSON value serializes");
            std::fs::write(&file, text + "\n")?;
            Ok(file)
        })
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The response as the Store's side would give it, for these Kinds. The
    /// type is non-exhaustive, so a test outside the core reads it from JSON.
    fn response(names: &[&str]) -> KindSchemasResponse {
        let kinds: Vec<_> = names
            .iter()
            .map(|name| {
                json!({
                    "name": name,
                    "of": { "type": "node" },
                    "schema": { "title": name, "type": "object" },
                })
            })
            .collect();
        serde_json::from_value(json!({ "kinds": kinds })).expect("a response")
    }

    fn schemas() -> KindSchemasResponse {
        response(&["account", "person"])
    }

    #[test]
    fn the_document_holds_one_schema_per_kind() {
        assert_eq!(
            document(&schemas()),
            json!({
                "account": { "title": "account", "type": "object" },
                "person": { "title": "person", "type": "object" },
            })
        );
        assert_eq!(document(&response(&[])), json!({}));
    }

    #[test]
    fn each_schema_has_its_own_file() {
        let directory = tempfile::tempdir().unwrap();
        let out = directory.path().join("nested/schemas");
        let files = write_files(&schemas(), &out).unwrap();
        let names: Vec<_> = files
            .iter()
            .map(|f| f.file_name().unwrap().to_str().unwrap().to_owned())
            .collect();
        assert_eq!(names, ["account.schema.json", "person.schema.json"]);
        let person: Value =
            serde_json::from_str(&std::fs::read_to_string(&files[1]).unwrap()).unwrap();
        assert_eq!(person, json!({ "title": "person", "type": "object" }));
    }
}
