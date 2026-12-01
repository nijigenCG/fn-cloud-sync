//! Version-pinned translations of the original build-time UI patches.
//! All changes apply only to the disposable staging copy. No provider or task
//! implementation is replaced and no frontend dependency is removed.

use anyhow::{ensure, Context, Result};
use flate2::{read::GzDecoder, Compression, GzBuilder};
use serde::de::{self, MapAccess, SeqAccess, Visitor};
use serde::{Deserialize, Deserializer};
use serde_json::{json, Value};
use sha2::{Digest, Sha256};
use std::fmt;
use std::fs::{self, OpenOptions};
use std::io::{Read, Write};
use std::os::unix::fs::{MetadataExt, OpenOptionsExt, PermissionsExt};
use std::path::Path;
use std::sync::atomic::{AtomicU64, Ordering};

pub const APP_ID: &str = "SYNO.SDS.DSCloudSync.Instance";
pub const VERSION: &str = "2.7.3-2721";
pub const CONFIG_SEMANTIC_SHA256: &str =
    "998011b51672910035080fc03acf7764635622c442234b749c0e5bd2efe56f54";
const MAX_CONFIG: usize = 8 * 1024 * 1024;
static SEQUENCE: AtomicU64 = AtomicU64::new(0);

fn hash(data: &[u8]) -> String {
    format!("{:x}", Sha256::digest(data))
}

struct UniqueValue(Value);

impl<'de> Deserialize<'de> for UniqueValue {
    fn deserialize<D: Deserializer<'de>>(deserializer: D) -> std::result::Result<Self, D::Error> {
        struct UniqueVisitor;
        impl<'de> Visitor<'de> for UniqueVisitor {
            type Value = UniqueValue;
            fn expecting(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
                formatter.write_str("JSON with unique object keys")
            }
            fn visit_bool<E: de::Error>(self, value: bool) -> std::result::Result<Self::Value, E> {
                Ok(UniqueValue(Value::Bool(value)))
            }
            fn visit_i64<E: de::Error>(self, value: i64) -> std::result::Result<Self::Value, E> {
                Ok(UniqueValue(value.into()))
            }
            fn visit_u64<E: de::Error>(self, value: u64) -> std::result::Result<Self::Value, E> {
                Ok(UniqueValue(value.into()))
            }
            fn visit_f64<E: de::Error>(self, value: f64) -> std::result::Result<Self::Value, E> {
                let number = serde_json::Number::from_f64(value)
                    .ok_or_else(|| E::custom("non-finite JSON number"))?;
                Ok(UniqueValue(Value::Number(number)))
            }
            fn visit_str<E: de::Error>(self, value: &str) -> std::result::Result<Self::Value, E> {
                Ok(UniqueValue(Value::String(value.to_owned())))
            }
            fn visit_string<E: de::Error>(
                self,
                value: String,
            ) -> std::result::Result<Self::Value, E> {
                Ok(UniqueValue(Value::String(value)))
            }
            fn visit_none<E: de::Error>(self) -> std::result::Result<Self::Value, E> {
                Ok(UniqueValue(Value::Null))
            }
            fn visit_unit<E: de::Error>(self) -> std::result::Result<Self::Value, E> {
                Ok(UniqueValue(Value::Null))
            }
            fn visit_seq<A: SeqAccess<'de>>(
                self,
                mut sequence: A,
            ) -> std::result::Result<Self::Value, A::Error> {
                let mut values = Vec::new();
                while let Some(UniqueValue(value)) = sequence.next_element()? {
                    values.push(value);
                }
                Ok(UniqueValue(Value::Array(values)))
            }
            fn visit_map<A: MapAccess<'de>>(
                self,
                mut map: A,
            ) -> std::result::Result<Self::Value, A::Error> {
                let mut object = serde_json::Map::new();
                while let Some(key) = map.next_key::<String>()? {
                    if object.contains_key(&key) {
                        return Err(de::Error::custom("duplicate JSON object key"));
                    }
                    let UniqueValue(value) = map.next_value()?;
                    object.insert(key, value);
                }
                Ok(UniqueValue(Value::Object(object)))
            }
        }
        deserializer.deserialize_any(UniqueVisitor)
    }
}

fn parse_unique(data: &[u8]) -> Result<Value> {
    Ok(serde_json::from_slice::<UniqueValue>(data)?.0)
}

fn canonical(data: &Value) -> Result<Vec<u8>> {
    // serde_json is built without preserve_order, so object keys are sorted.
    // The version-pinned vendor config is ASCII; Python's ensure_ascii=True
    // and serde_json produce the same canonical bytes for this input.
    let bytes = serde_json::to_vec(data)?;
    ensure!(
        bytes.is_ascii(),
        "unsupported non-ASCII vendor UI configuration"
    );
    Ok(bytes)
}

fn read_regular(path: &Path, maximum: usize) -> Result<Vec<u8>> {
    let metadata = fs::symlink_metadata(path)?;
    ensure!(
        metadata.is_file() && metadata.len() <= maximum as u64,
        "expected a bounded regular UI file: {}",
        path.display()
    );
    let content = fs::read(path)?;
    ensure!(content.len() <= maximum, "UI file exceeds maximum size");
    Ok(content)
}

fn replace(path: &Path, bytes: &[u8]) -> Result<()> {
    let mode = fs::metadata(path)?.mode() & 0o777;
    let temporary = path.with_file_name(format!(
        ".ui-config-{}-{}",
        std::process::id(),
        SEQUENCE.fetch_add(1, Ordering::Relaxed)
    ));
    let outcome = (|| -> Result<()> {
        let mut file = OpenOptions::new()
            .write(true)
            .create_new(true)
            .mode(mode)
            .open(&temporary)?;
        file.set_permissions(fs::Permissions::from_mode(mode))?;
        file.write_all(bytes)?;
        file.sync_all()?;
        fs::rename(&temporary, path)?;
        Ok(())
    })();
    let _ = fs::remove_file(temporary);
    outcome
}

fn gzip(bytes: &[u8]) -> Result<Vec<u8>> {
    let mut encoder = GzBuilder::new()
        .mtime(0)
        .write(Vec::new(), Compression::new(9));
    encoder.write_all(bytes)?;
    Ok(encoder.finish()?)
}

pub fn patch_cloudsync_standalone(app: &Path) -> Result<Value> {
    patch_standalone_with_fingerprint(app, CONFIG_SEMANTIC_SHA256)
}

fn patch_standalone_with_fingerprint(app: &Path, expected: &str) -> Result<Value> {
    let path = app.join("config");
    let original = read_regular(&path, MAX_CONFIG)?;
    let mut config = parse_unique(&original)?;
    let application = config
        .get("dscs_package.js")
        .and_then(|value| value.get(APP_ID))
        .context("Cloud Sync application declaration is missing")?;
    ensure!(
        application["version"] == VERSION
            && application["type"] == "app"
            && application["appWindow"] == "SYNO.SDS.DSCloudSync.View.MainWindow",
        "unsupported Cloud Sync application metadata"
    );
    if let Some(standalone) = application.get("allowStandalone") {
        ensure!(standalone == true, "unexpected existing standalone setting");
    }
    let changed = application.get("allowStandalone") != Some(&Value::Bool(true));
    let mut unpatched = config.clone();
    unpatched["dscs_package.js"][APP_ID]
        .as_object_mut()
        .context("invalid application object")?
        .remove("allowStandalone");
    ensure!(
        hash(&canonical(&unpatched)?) == expected,
        "Cloud Sync config differs from the analyzed ARMv8 2.7.3-2721 input"
    );
    let compressed_path = app.join("config.gz");
    let has_compressed = match fs::symlink_metadata(&compressed_path) {
        Ok(_) => true,
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => false,
        Err(error) => return Err(error.into()),
    };
    if has_compressed {
        let compressed = read_regular(&compressed_path, MAX_CONFIG)?;
        let mut expanded = Vec::new();
        GzDecoder::new(compressed.as_slice())
            .take((MAX_CONFIG + 1) as u64)
            .read_to_end(&mut expanded)
            .context("invalid compressed UI config")?;
        ensure!(
            expanded.len() <= MAX_CONFIG
                && canonical(&parse_unique(&expanded)?)? == canonical(&config)?,
            "compressed UI config disagrees with config"
        );
    }
    config["dscs_package.js"][APP_ID]["allowStandalone"] = Value::Bool(true);
    let updated = if changed {
        let mut updated = canonical(&config)?;
        updated.push(b'\n');
        replace(&path, &updated)?;
        if has_compressed {
            replace(&compressed_path, &gzip(&updated)?)?;
        }
        updated
    } else {
        original.clone()
    };
    Ok(json!({
        "application":APP_ID,"version":VERSION,"changed":changed,"change":{"allowStandalone":true},
        "config_sha256_before":hash(&original),"config_sha256_after":hash(&updated),
        "compressed_config_updated":changed && has_compressed,
        "browser_query_required":format!("?launchApp={APP_ID}"),
        "source":"faithful translation of tools/ui_manifest.py::patch_cloudsync_standalone"
    }))
}

fn patch_javascript(path: &Path, replacements: &[(&str, &str)]) -> Result<Value> {
    let original = read_regular(path, 16 * 1024 * 1024)?;
    let mut source = String::from_utf8(original.clone())?;
    for (before, after) in replacements {
        ensure!(
            source.matches(before).count() == 1,
            "unexpected vendor JavaScript in {}",
            path.display()
        );
        source = source.replace(before, after);
    }
    replace(path, source.as_bytes())?;
    let compressed_path = path.with_extension("js.gz");
    let compressed = gzip(source.as_bytes())?;
    if compressed_path.exists() {
        read_regular(&compressed_path, 16 * 1024 * 1024)?;
        replace(&compressed_path, &compressed)?;
    } else {
        let mut file = OpenOptions::new()
            .write(true)
            .create_new(true)
            .mode(0o644)
            .open(&compressed_path)?;
        file.write_all(&compressed)?;
    }
    Ok(
        json!({"sha256_before":hash(&original),"sha256_after":hash(source.as_bytes()),"replacement_count":replacements.len()}),
    )
}

pub fn patch_file_chooser(root: &Path, app: &Path) -> Result<Value> {
    let application = patch_javascript(
        &app.join("dscs_package.js"),
        &[(
            "needrw:false,enumC2Share:true,usage:{type:\"chooseDir\"}",
            "needrw:false,enumC2Share:true,fnosLocalPaths:true,usage:{type:\"chooseDir\"}",
        )],
    )?;
    let chooser = patch_javascript(&root.join("usr/syno/synoman/webman/modules/FileChooser/FileChooser.js"), &[
        ("c=SYNO.SDS.Utils.FileChooser.Utils.ParseTreeNode(c,d);",
         "c=SYNO.SDS.Utils.FileChooser.Utils.ParseTreeNode(c,d,b.fnosLocalPaths);"),
        ("additional:[\"real_path\",\"size\",\"owner\",\"time\",\"perm\",\"type\",\"mount_point_type\",\"is_recycle_bin\"]",
         "additional:b.fnosLocalPaths?[\"real_path\"]:[\"real_path\",\"size\",\"owner\",\"time\",\"perm\",\"type\",\"mount_point_type\",\"is_recycle_bin\"]"),
        ("ParseTreeNode:function(a,d){var b;var c=0;",
         "ParseTreeNode:function(a,d,fnosLocalPaths){if(fnosLocalPaths&&d.id!==\"fm_root\"&&d.id!==\"fm_fav_root\"){return{id:d.attributes.type+a.path,leaf:false,draggable:false,spath:a.path,path:a.additional.real_path,qtip:a.name,text:a.name,is_snapshot:a.is_snapshot,is_recycle_bin:SYNO.SDS.Utils.FileChooser.Utils.isRecycleBinFolder(a.path),type:d.attributes.type,children:a.children};}var b;var c=0;"),
    ])?;
    Ok(
        json!({"cloudsync_application":application,"file_chooser":chooser,
        "source":"same literal replacements as baseline lab/build-fnos-app.py; provider and task APIs unchanged"}),
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    fn fixture() -> Value {
        json!({"dscs_package.js":{APP_ID:{"version":VERSION,"type":"app","appWindow":"SYNO.SDS.DSCloudSync.View.MainWindow","depend":["gd","bd","od_v1"]}},"core.js":{"core":{"depend":[]}}})
    }

    #[test]
    fn standalone_changes_only_flag_and_is_idempotent() {
        let directory = tempfile::tempdir().unwrap();
        let original = fixture();
        let bytes = canonical(&original).unwrap();
        fs::write(directory.path().join("config"), &bytes).unwrap();
        fs::write(directory.path().join("config.gz"), gzip(&bytes).unwrap()).unwrap();
        let expected = hash(&bytes);
        let first = patch_standalone_with_fingerprint(directory.path(), &expected).unwrap();
        assert_eq!(first["changed"], true);
        let mut updated =
            parse_unique(&fs::read(directory.path().join("config")).unwrap()).unwrap();
        updated["dscs_package.js"][APP_ID]
            .as_object_mut()
            .unwrap()
            .remove("allowStandalone");
        assert_eq!(updated, original);
        assert_eq!(
            patch_standalone_with_fingerprint(directory.path(), &expected).unwrap()["changed"],
            false
        );
    }

    #[test]
    fn rejects_duplicate_keys_wrong_fingerprint_and_stale_gzip() {
        assert!(parse_unique(br#"{"a":{"b":1,"b":1}}"#).is_err());
        let directory = tempfile::tempdir().unwrap();
        let bytes = canonical(&fixture()).unwrap();
        fs::write(directory.path().join("config"), &bytes).unwrap();
        assert!(patch_standalone_with_fingerprint(directory.path(), "wrong").is_err());
        fs::write(directory.path().join("config.gz"), gzip(b"{}").unwrap()).unwrap();
        assert!(patch_standalone_with_fingerprint(directory.path(), &hash(&bytes)).is_err());
        assert_eq!(fs::read(directory.path().join("config")).unwrap(), bytes);
    }

    #[test]
    fn javascript_patch_preserves_provider_catalog_and_rejects_drift() {
        let directory = tempfile::tempdir().unwrap();
        let path = directory.path().join("app.js");
        let catalog = r#"WizardDefaultClientArray=["gd","bd","od_v1","gsd","spo"]"#;
        fs::write(&path, format!("{catalog};oldMarker;")).unwrap();
        patch_javascript(&path, &[("oldMarker", "newMarker")]).unwrap();
        let modified = fs::read_to_string(&path).unwrap();
        assert!(modified.starts_with(catalog));
        let mut decoded = String::new();
        GzDecoder::new(fs::File::open(path.with_extension("js.gz")).unwrap())
            .read_to_string(&mut decoded)
            .unwrap();
        assert_eq!(decoded, modified);
        assert!(patch_javascript(&path, &[("oldMarker", "newMarker")]).is_err());
        fs::write(&path, "oldMarker;oldMarker;").unwrap();
        assert!(patch_javascript(&path, &[("oldMarker", "newMarker")]).is_err());
    }
}
