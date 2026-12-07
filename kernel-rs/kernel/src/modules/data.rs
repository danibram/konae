use std::{
    collections::{BTreeMap, BTreeSet, HashSet},
    path::Path,
    sync::OnceLock,
};

use anyhow::{Context, Result, ensure};
use serde::Deserialize;
use serde_json::Value;

use super::registry;

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
struct ModuleData {
    version: u64,
    components: Vec<String>,
    #[serde(default)]
    reserved: Vec<String>,
    #[serde(default)]
    migrations: Vec<String>,
    #[serde(default)]
    objects: Option<BlobInventoryProvider>,
}

#[derive(Clone, Copy, Debug, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "kebab-case")]
enum BlobInventoryProvider {
    FileIndex,
    IntakeVersions,
    Documents,
}

impl BlobInventoryProvider {
    fn as_str(self) -> &'static str {
        match self {
            Self::FileIndex => "file-index",
            Self::IntakeVersions => "intake-versions",
            Self::Documents => "documents",
        }
    }
}

fn parse_data_registry(registry: &Value) -> Result<BTreeMap<String, ModuleData>> {
    let modules = registry["modules"]
        .as_object()
        .context("Module registry has no modules object.")?;
    modules
        .iter()
        .filter_map(|(name, description)| {
            description.get("data").map(|data| {
                serde_json::from_value(data.clone())
                    .with_context(|| format!("Module {name} has invalid data metadata."))
                    .map(|data| (name.clone(), data))
            })
        })
        .collect()
}

fn data_registry() -> &'static BTreeMap<String, ModuleData> {
    static DATA: OnceLock<BTreeMap<String, ModuleData>> = OnceLock::new();
    DATA.get_or_init(|| {
        parse_data_registry(registry()).expect("modules.json data metadata is valid")
    })
}

pub fn reserved_names() -> Vec<String> {
    data_registry()
        .values()
        .flat_map(|data| data.reserved.iter().cloned())
        .collect()
}

pub fn is_reserved_name(name: &str) -> bool {
    data_registry().values().any(|data| {
        data.reserved
            .iter()
            .any(|reserved| reserved.eq_ignore_ascii_case(name))
    })
}

pub fn export_components() -> Vec<String> {
    data_registry()
        .values()
        .flat_map(|data| data.components.iter().cloned())
        .collect::<BTreeSet<_>>()
        .into_iter()
        .collect()
}

pub fn data_version(module: &str) -> Option<u64> {
    data_registry().get(module).map(|data| data.version)
}

pub fn has_migration(module: &str, migration: &str) -> bool {
    data_registry().get(module).is_some_and(|data| {
        data.migrations
            .iter()
            .any(|registered| registered == migration)
    })
}

pub fn object_inventory(module: &str) -> Option<&'static str> {
    data_registry()
        .get(module)?
        .objects
        .map(BlobInventoryProvider::as_str)
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct BlobReference {
    pub module: String,
    pub id: String,
    pub size: u64,
}

pub(crate) fn blob_bytes(root: &Path, app: &str) -> Result<u64> {
    Ok(blob_references(root, app)?.iter().fold(0, |total, reference| total.saturating_add(reference.size)))
}

pub fn blob_references(root: &Path, app: &str) -> Result<Vec<BlobReference>> {
    blob_references_in_data_dir(&crate::layout::data(root, app))
}

fn collect_blob_references<'a, P>(
    inventories: impl IntoIterator<Item = (&'a str, P)>,
    mut read: impl FnMut(P) -> Result<Vec<(String, u64)>>,
) -> Result<Vec<BlobReference>> {
    let mut references = BTreeMap::<String, BlobReference>::new();
    for (module, provider) in inventories {
        for (id, size) in read(provider)? {
            if let Some(existing) = references.get(&id) {
                ensure!(
                    existing.size == size,
                    "Modules {} and {module} disagree about blob {id}'s size.",
                    existing.module
                );
            } else {
                references.insert(
                    id.clone(),
                    BlobReference {
                        module: module.to_owned(),
                        id,
                        size,
                    },
                );
            }
        }
    }
    Ok(references.into_values().collect())
}

#[cfg(test)]
pub(crate) fn blob_references_with(
    root: &Path,
    app: &str,
    inventories: &BTreeMap<String, String>,
    mut read: impl FnMut(&str, &Path, &str) -> Result<Vec<(String, u64)>>,
) -> Result<Vec<BlobReference>> {
    collect_blob_references(
        inventories
            .iter()
            .map(|(module, provider)| (module.as_str(), provider.as_str())),
        |provider| read(provider, root, app),
    )
}

pub fn blob_references_in_data_dir(directory: &Path) -> Result<Vec<BlobReference>> {
    read_data_inventories(|provider| match provider {
        BlobInventoryProvider::FileIndex => crate::file_store::file_references_with_pending_uploads(
            &directory.join("files"), &directory.join("database.sqlite"),
        ),
        BlobInventoryProvider::IntakeVersions => {
            crate::file_intake::blob_references(&directory.join("database.sqlite"))
        }
        BlobInventoryProvider::Documents => crate::documents::blob_references_in(directory),
    })
}

pub(crate) fn blob_references_for_copy(
    root: &Path,
    app: &str,
    open: impl FnOnce(&Path) -> Result<crate::app_recovery::ProtectedConnection>,
) -> Result<Vec<BlobReference>> {
    let directory = crate::layout::data(root, app);
    let database = directory.join("database.sqlite");
    let connection = crate::app_db::database_entry_present(&database)?
        .then(|| open(&database))
        .transpose()?;
    let connection = connection.as_deref();
    read_data_inventories(|provider| match (provider, connection) {
        (BlobInventoryProvider::FileIndex, _) => {
            crate::file_store::file_references_from_view(&directory.join("files"), connection)
        }
        (BlobInventoryProvider::IntakeVersions, Some(db)) => crate::file_intake::blob_references_from_view(db),
        (BlobInventoryProvider::Documents, Some(db)) => crate::documents::blob_references_from_view(db),
        (_, None) => Ok(Vec::new()),
    })
}

fn read_data_inventories(
    read: impl FnMut(BlobInventoryProvider) -> Result<Vec<(String, u64)>>,
) -> Result<Vec<BlobReference>> {
    collect_blob_references(
        data_registry()
            .iter()
            .filter_map(|(module, data)| data.objects.map(|provider| (module.as_str(), provider))),
        read,
    )
}

pub fn blob_references_in_files_dir(directory: &Path) -> Result<Vec<BlobReference>> {
    collect_blob_references(
        [("files", directory)],
        crate::file_store::file_index_references_in,
    )
}

pub fn data_versions() -> BTreeMap<String, u64> {
    data_registry()
        .iter()
        .map(|(module, data)| (module.clone(), data.version))
        .collect()
}

pub fn data_versions_for_components<'a>(
    components: impl IntoIterator<Item = &'a str>,
) -> BTreeMap<String, u64> {
    let components = components.into_iter().collect::<HashSet<_>>();
    data_registry()
        .iter()
        .filter(|(_, data)| {
            data.components
                .iter()
                .any(|component| components.contains(component.as_str()))
        })
        .map(|(module, data)| (module.clone(), data.version))
        .collect()
}

pub fn check_data_versions(versions: &BTreeMap<String, u64>) -> Result<()> {
    for (module, version) in versions {
        let expected = data_version(module)
            .with_context(|| format!("The package names unknown module data {module}."))?;
        let legacy_files = module == "files" && *version == 1 && expected == 2;
        ensure!(
            *version == expected || legacy_files,
            "Module {module} data version {version} is not supported. This Kernel reads version {expected}."
        );
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::modules::{defaults, is_on};
    use serde_json::json;

    #[test]
    fn module_data_metadata_rejects_malformed_entries_instead_of_omitting_them() {
        let malformed = [
            json!({"version": 1}),
            json!({"components": ["database"]}),
            json!({"version": "1", "components": ["database"]}),
            json!({"version": 1, "components": "database"}),
            json!({"version": 1, "components": ["database"], "reserved": "__konae_hidden"}),
            json!({"version": 1, "components": ["database"], "objects": "future-provider"}),
            json!({"version": 1, "components": ["database"], "futureField": true}),
        ];
        for data in malformed {
            let registry = json!({"modules": {
                "valid": {"data": {"version": 1, "components": ["database"]}},
                "invalid": {"data": data}
            }});
            assert!(
                parse_data_registry(&registry).is_err(),
                "accepted malformed metadata: {data}"
            );
        }

        let registry = json!({"modules": {"without-data": {"summary": "metadata-free module"}}});
        assert!(parse_data_registry(&registry).unwrap().is_empty());
    }

    #[test]
    fn private_blob_provider_joins_shared_inventory_when_files_is_off() {
        let root = std::env::temp_dir().join(format!("konae-inventory-{}", uuid::Uuid::new_v4()));
        let app = "fixture";
        let inventories = BTreeMap::from([
            ("files".to_owned(), "file-index".to_owned()),
            ("private-test".to_owned(), "private-test".to_owned()),
        ]);
        let references =
            blob_references_with(&root, app, &inventories, |provider, _, _| match provider {
                "file-index" => Ok(vec![("00000000-0000-4000-8000-000000000001".into(), 4)]),
                "private-test" => Ok(vec![("00000000-0000-4000-8000-000000000002".into(), 9)]),
                _ => unreachable!(),
            })
            .unwrap();
        assert!(!is_on(&defaults(), "files"));
        assert_eq!(
            references
                .iter()
                .map(|reference| reference.id.as_str())
                .collect::<Vec<_>>(),
            [
                "00000000-0000-4000-8000-000000000001",
                "00000000-0000-4000-8000-000000000002",
            ]
        );
        assert_eq!(references[1].module, "private-test");
        let _ = std::fs::remove_dir_all(root);
    }

    #[test]
    fn data_versions_are_portable_and_reject_unknown_or_incompatible_state() {
        assert!(is_reserved_name("__konae_ftps_uploads"));
        let current = data_versions();
        assert!(check_data_versions(&current).is_ok());
        let mut legacy = current.clone();
        legacy.insert("files".into(), 1);
        assert!(check_data_versions(&legacy).is_ok());
        let mut unknown = current.clone();
        unknown.insert("future-private".into(), 1);
        assert!(
            check_data_versions(&unknown)
                .unwrap_err()
                .to_string()
                .contains("unknown module data future-private")
        );
        let mut incompatible = current;
        incompatible.insert("files".into(), 99);
        assert!(
            check_data_versions(&incompatible)
                .unwrap_err()
                .to_string()
                .contains("Module files data version 99 is not supported")
        );
    }
}
