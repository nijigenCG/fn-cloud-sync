//! Every policy case in upstream tests/test_configure.cpp is retained here.
use super::*;
use std::cell::Cell;
use std::os::unix::fs::symlink;

struct Fixture {
    directory: tempfile::TempDir,
    accounts: BTreeMap<String, String>,
    table: Value,
}

fn volume(name: &str, uuid: &str, filesystem: &str) -> Value {
    json!({"target":name,"fstype":filesystem,"uuid":uuid,"fsroot":"/"})
}

fn table(entries: Vec<Value>) -> Value {
    json!({"filesystems": entries})
}

impl Fixture {
    fn new() -> Self {
        let directory = tempfile::Builder::new()
            .prefix("cloudsync-config-test-")
            .tempdir()
            .unwrap();
        for path in [
            "vol1/@team",
            "vol1/@appshare",
            "vol1/1000",
            "vol1/1001",
            "vol1/1002",
            "vol1/unrelated",
            "vol2/@team",
            "vol01/@team",
        ] {
            fs::create_dir_all(directory.path().join(path)).unwrap();
        }
        symlink(
            directory.path().join("vol1/@team"),
            directory.path().join("vol1/1003"),
        )
        .unwrap();
        Self {
            directory,
            accounts: BTreeMap::from([
                ("1000".into(), "alice".into()),
                ("1001".into(), "name.too.long.for.alias".into()),
                ("1003".into(), "linked".into()),
            ]),
            table: table(vec![
                volume("/vol1", "disk-a", "btrfs"),
                volume("/vol2", "disk-b", "xfs"),
                volume("/vol01", "ignored", "btrfs"),
                volume("/vol1/1000/nested", "nested-a", "btrfs"),
            ]),
        }
    }

    fn discover(&self, table: &Value) -> Value {
        discover_shares(table, &self.accounts, self.directory.path()).unwrap()
    }

    fn base(&self) -> Value {
        self.discover(&self.table)
    }
}

#[test]
fn upstream_discovery_exposes_only_recognized_fnos_directories() {
    let fixture = Fixture::new();
    let base = fixture.base();
    assert_eq!(base.as_object().unwrap().len(), 5);
    assert_eq!(base["vol1-user-alice"]["path"], "/vol1/1000");
    assert_eq!(base["vol1-user-1001"]["path"], "/vol1/1001");
    assert!(base["vol1-user-linked"].is_null());
    assert!(base["vol1-user-1002"].is_null());
    assert_eq!(
        base["vol1-user-alice"]["nested"]["/nested"],
        json!(["nested-a", "/"])
    );
    validate_previous_shares(&base, &base).unwrap();
}

#[test]
fn upstream_saved_mapping_rejects_missing_registered_directory() {
    let fixture = Fixture::new();
    let base = fixture.base();
    let mut missing = base.clone();
    missing.as_object_mut().unwrap().remove("vol1-team");
    assert!(validate_previous_shares(&missing, &base).is_err());
}

#[test]
fn upstream_saved_mapping_rejects_replacement_volume_uuid() {
    let fixture = Fixture::new();
    let changed = table(vec![
        volume("/vol1", "replacement", "btrfs"),
        volume("/vol2", "disk-b", "xfs"),
        volume("/vol1/1000/nested", "nested-a", "btrfs"),
    ]);
    assert!(validate_previous_shares(&fixture.discover(&changed), &fixture.base()).is_err());
}

#[test]
fn upstream_saved_mapping_rejects_replacement_or_missing_nested_mount() {
    let fixture = Fixture::new();
    let changed = table(vec![
        volume("/vol1", "disk-a", "btrfs"),
        volume("/vol2", "disk-b", "xfs"),
        volume("/vol1/1000/nested", "nested-b", "btrfs"),
    ]);
    assert!(validate_previous_shares(&fixture.discover(&changed), &fixture.base()).is_err());
    let missing = table(vec![
        volume("/vol1", "disk-a", "btrfs"),
        volume("/vol2", "disk-b", "xfs"),
    ]);
    assert!(validate_previous_shares(&fixture.discover(&missing), &fixture.base()).is_err());
}

#[test]
fn upstream_saved_mapping_rejects_changed_nested_subvolume_root() {
    let fixture = Fixture::new();
    let base = fixture.base();
    let mut changed = base.clone();
    changed["vol1-user-alice"]["nested"] = json!({"/nested":["nested-a","/other-subvolume"]});
    assert!(validate_previous_shares(&changed, &base).is_err());
}

#[test]
fn upstream_saved_mapping_allows_new_shares_and_rejects_malformed_state() {
    let fixture = Fixture::new();
    let base = fixture.base();
    let mut addition = base.clone();
    addition["vol3-team"] = json!({"path":"/vol3/@team","uuid":"new","nested":{}});
    validate_previous_shares(&addition, &base).unwrap();
    assert!(validate_previous_shares(&base, &json!([])).is_err());
    assert!(validate_previous_shares(&json!([]), &base).is_err());
}

#[test]
fn upstream_discovery_rejects_unknown_identity_malformed_table_and_duplicate_mounts() {
    let fixture = Fixture::new();
    for invalid in [
        table(vec![volume("/vol1", "", "btrfs")]),
        json!({}),
        table(vec![
            volume("/vol1", "disk-a", "btrfs"),
            volume("/vol1", "disk-a", "btrfs"),
        ]),
    ] {
        assert!(discover_shares(&invalid, &fixture.accounts, fixture.directory.path()).is_err());
    }
}

#[test]
fn upstream_bind_directory_rejects_symlinks_parent_traversal_missing_and_relative_paths() {
    let fixture = Fixture::new();
    require_safe_directory(&fixture.directory.path().join("vol1/@team")).unwrap();
    for invalid in [
        fixture.directory.path().join("vol1/1003"),
        fixture.directory.path().join("vol1/1003/.."),
        fixture.directory.path().join("vol1/missing"),
        PathBuf::from("."),
    ] {
        assert!(require_safe_directory(&invalid).is_err());
    }
}

#[test]
fn upstream_remount_retains_readonly_and_matches_only_complete_ro_tokens() {
    assert_eq!(
        remount_options("ro,nosuid,nodev"),
        "remount,bind,nosuid,nodev,noexec,ro"
    );
    assert_eq!(
        remount_options("rw,relatime"),
        "remount,bind,nosuid,nodev,noexec"
    );
    assert_eq!(
        remount_options("errors=remount-ro,rw"),
        "remount,bind,nosuid,nodev,noexec"
    );
}

#[test]
fn upstream_recursive_remount_validates_root_boundary_and_lexical_path() {
    let target = Path::new("/application/root/volume1/data");
    let root = target.to_str().unwrap();
    validate_submounts(
        &table(vec![
            json!({"target":root,"vfs-options":"rw"}),
            json!({"target":format!("{root}/nested"),"vfs-options":"ro"}),
        ]),
        target,
    )
    .unwrap();
    for invalid in [
        table(vec![]),
        table(vec![json!({"target":"/host","vfs-options":"rw"})]),
        table(vec![
            json!({"target":format!("{root}/nested"),"vfs-options":"ro"}),
        ]),
        table(vec![
            json!({"target":root,"vfs-options":"rw"}),
            json!({"target":format!("{root}/../elsewhere"),"vfs-options":"rw"}),
        ]),
    ] {
        assert!(validate_submounts(&invalid, target).is_err());
    }
}

#[test]
fn cpp_path_component_semantics_are_preserved() {
    let directory = tempfile::tempdir().unwrap();
    let root = directory.path().to_str().unwrap();
    fs::create_dir(directory.path().join("child")).unwrap();
    assert!(require_safe_directory(Path::new(&format!("{root}/./child"))).is_err());
    assert!(require_safe_directory(Path::new(&format!("{root}/child/"))).is_err());
    require_safe_directory(Path::new(&format!("{root}//child"))).unwrap();
    require_safe_directory(Path::new("///")).unwrap();
    for (input, expected) in [
        ("/a//b", "/a/b"),
        ("/a/./b", "/a/b"),
        ("/a/../b", "/b"),
        ("/a/b/..", "/a/"),
        ("/a/.", "/a/"),
        ("/../../a", "/a"),
        ("/a/../", "/"),
    ] {
        assert_eq!(
            absolute_normal(Path::new(input)).unwrap().as_os_str(),
            expected
        );
    }
    assert!(absolute_normal(Path::new("")).is_err());
    let target = Path::new("/root/volume1/data");
    assert!(validate_submounts(
        &table(vec![
            json!({"target":"/root/volume1/data","vfs-options":"rw"}),
            json!({"target":"/root/volume1/data/./child","vfs-options":"rw"}),
        ]),
        target
    )
    .is_err());
}

#[test]
fn malformed_findmnt_targets_and_options_fail_closed() {
    for target in [Value::Null, json!(""), json!("relative"), json!(7)] {
        assert!(mounts(&table(vec![json!({"target":target})])).is_err());
    }
    assert!(validate_submounts(
        &table(vec![json!({"target":"/data","vfs-options":null})]),
        Path::new("/data")
    )
    .is_err());
    assert!(validate_submounts(
        &table(vec![
            json!({"target":"/data","vfs-options":"rw"}),
            json!({"target":"/database","vfs-options":"rw"}),
        ]),
        Path::new("/data")
    )
    .is_err());
}

#[test]
fn original_alias_patterns_and_filesystem_allowlist_are_retained() {
    for valid in ["/vol1", "/vol10", "/vol9999"] {
        assert!(volume_name(valid));
    }
    for invalid in ["/vol0", "/vol01", "/vol", "/volume1", "/vol1/", "/vol1x"] {
        assert!(!volume_name(invalid));
    }
    assert!(safe_name("user_Name-123456", 16));
    assert!(!safe_name("user_Name-1234567", 16));
    assert!(!safe_name("名字", 16));
    assert!(!safe_name("alice.test", 16));
    let fixture = Fixture::new();
    assert_eq!(
        fixture
            .discover(&table(vec![volume("/vol1", "disk-a", "ext4")]))
            .as_object()
            .unwrap()
            .len(),
        4
    );
    assert_eq!(
        fixture.discover(&table(vec![volume("/vol1", "disk-a", "tmpfs")])),
        json!({})
    );
}

#[test]
fn json11_whitespace_unicode_and_numeric_serialization_are_preserved() {
    assert_eq!(
        json_dump(&json!({"z":[null,true,"a\n\u{2028}\u{2029}"],"a":{"uuid":"disk"}})),
        "{\"a\": {\"uuid\": \"disk\"}, \"z\": [null, true, \"a\\n\\u2028\\u2029\"]}"
    );
    for (input, expected) in [
        ("1.0", "1"),
        ("-0.0", "-0"),
        ("0.1", "0.10000000000000001"),
        ("1e20", "1e+20"),
        ("1e-5", "1.0000000000000001e-05"),
        ("2147483648", "2147483648"),
        ("9007199254740993", "9007199254740992"),
    ] {
        assert_eq!(json_dump(&serde_json::from_str(input).unwrap()), expected);
    }
    validate_previous_shares(&json!({"x":[1.0]}), &json!({"x":[1]})).unwrap();
}

#[test]
fn internal_passwd_preserves_first_match_and_original_field_splitting() {
    let directory = tempfile::tempdir().unwrap();
    fs::create_dir(directory.path().join("etc")).unwrap();
    let passwd = directory.path().join("etc/passwd");
    fs::write(
        &passwd,
        "other:x:1:2::/:\ncloudsync-admin:x:1024:100::/var/services/homes/cloudsync-admin:/bin/sh\ncloudsync-admin:x:999:999::/:\n",
    )
    .unwrap();
    let account = internal_account(directory.path()).unwrap();
    assert_eq!(&account[..4], ["cloudsync-admin", "x", "1024", "100"]);
    assert_eq!(split("a:b::", ':'), ["a", "b", ""]);
    assert!(split("", ':').is_empty());
    fs::write(&passwd, "cloudsync-admin:x:1:\n").unwrap();
    assert!(internal_account(directory.path()).is_err());
    fs::write(&passwd, "other:x:1:2::/:\n").unwrap();
    assert!(internal_account(directory.path()).unwrap().is_empty());
    for valid in ["0", "001024", "4294967295"] {
        assert!(identity_number(valid).is_ok());
    }
    for invalid in ["", "+1", "-1", " 1", "1 ", "1x", "4294967296"] {
        assert!(identity_number(invalid).is_err());
    }
}

fn api_response(status: i32, body: &str) -> HttpResponse {
    HttpResponse {
        status,
        headers: vec![],
        body: body.into(),
    }
}

#[test]
fn api_success_and_error_contract_and_transport_classification_are_preserved() {
    assert_eq!(
        parse_api_response(
            "SYNO.API.Auth",
            "login",
            api_response(200, r#"{"success":true,"data":{"sid":"abc"}}"#)
        )
        .unwrap(),
        json!({"sid":"abc"})
    );
    assert_eq!(
        parse_api_response(
            "SYNO.API.Auth",
            "login",
            api_response(200, r#"{"success":true}"#)
        )
        .unwrap(),
        Value::Null
    );
    for (status, body, message) in [
        (
            200,
            "x",
            "Native API returned invalid JSON: SYNO.API.Auth.login HTTP 200",
        ),
        (
            403,
            r#"{"success":false,"error":{"code":105}}"#,
            "Native API configuration failed: SYNO.API.Auth code=105",
        ),
        (
            200,
            r#"{"success":false,"error":{"code":105.9}}"#,
            "Native API configuration failed: SYNO.API.Auth code=105",
        ),
        (
            200,
            r#"{"success":1}"#,
            "Native API configuration failed: SYNO.API.Auth code=unknown",
        ),
        (
            503,
            r#"{"success":true}"#,
            "Native API configuration failed: SYNO.API.Auth code=unknown",
        ),
    ] {
        let error =
            parse_api_response("SYNO.API.Auth", "login", api_response(status, body)).unwrap_err();
        assert_eq!(error.to_string(), message);
        assert!(error.downcast_ref::<TransportError>().is_none());
    }
}

#[test]
fn login_retries_only_transport_failures_at_original_fifty_attempt_limit() {
    let attempts = Cell::new(0);
    let sleeps = Cell::new(0);
    let result = retry_login(
        || {
            attempts.set(attempts.get() + 1);
            if attempts.get() < 3 {
                Err(TransportError.into())
            } else {
                Ok(json!({"sid":"ready"}))
            }
        },
        || sleeps.set(sleeps.get() + 1),
    )
    .unwrap();
    assert_eq!(result["sid"], "ready");
    assert_eq!((attempts.get(), sleeps.get()), (3, 2));
    attempts.set(0);
    sleeps.set(0);
    let error = retry_login(
        || {
            attempts.set(attempts.get() + 1);
            Err(TransportError.into())
        },
        || sleeps.set(sleeps.get() + 1),
    )
    .unwrap_err();
    assert_eq!(
        error.to_string(),
        "Native management listener did not become ready"
    );
    assert_eq!((attempts.get(), sleeps.get()), (50, 49));
    attempts.set(0);
    sleeps.set(0);
    assert!(retry_login(
        || {
            attempts.set(attempts.get() + 1);
            Err(anyhow!("API denied"))
        },
        || sleeps.set(sleeps.get() + 1),
    )
    .is_err());
    assert_eq!((attempts.get(), sleeps.get()), (1, 0));
}

#[test]
fn credential_handoff_is_private_exact_and_never_overwrites_or_follows_symlinks() {
    let directory = tempfile::tempdir().unwrap();
    let path = directory.path().join(".cloudsync-sso-password");
    write_password(&path, "Aa1!original-secret").unwrap();
    assert_eq!(fs::read(&path).unwrap(), b"Aa1!original-secret");
    assert_eq!(fs::metadata(&path).unwrap().mode() & 0o777, 0o600);
    assert!(write_password(&path, "replacement").is_err());
    assert_eq!(fs::read(&path).unwrap(), b"Aa1!original-secret");
    let linked = directory.path().join("linked");
    symlink(&path, &linked).unwrap();
    assert!(write_password(&linked, "replacement").is_err());
    assert_eq!(fs::read(&path).unwrap(), b"Aa1!original-secret");
}

#[test]
fn original_share_database_backup_is_byte_exact_private_and_exclusive() {
    let directory = tempfile::tempdir().unwrap();
    let source = directory.path().join("synoshare.db");
    let backup = directory.path().join("synoshare.before-fnos-storage.db");
    let bytes = b"\0original BDB bytes\xff\xfe\n";
    fs::write(&source, bytes).unwrap();
    copy_share_database(&source, &backup).unwrap();
    assert_eq!(fs::read(&backup).unwrap(), bytes);
    assert_eq!(fs::metadata(&backup).unwrap().mode() & 0o777, 0o600);
    fs::write(&source, b"replacement").unwrap();
    assert!(copy_share_database(&source, &backup).is_err());
    assert_eq!(fs::read(&backup).unwrap(), bytes);
}

#[test]
fn obsolete_credential_cleanup_matches_filesystem_remove() {
    let directory = tempfile::tempdir().unwrap();
    let file = directory.path().join("bootstrap.password");
    remove_if_present(&file).unwrap();
    fs::write(&file, "legacy").unwrap();
    remove_if_present(&file).unwrap();
    assert!(!file.exists());
    fs::create_dir(&file).unwrap();
    remove_if_present(&file).unwrap();
    assert!(!file.exists());
}

#[test]
fn command_argument_count_keeps_original_usage_error() {
    assert_eq!(
        configure_main(&["configure".into()])
            .unwrap_err()
            .to_string(),
        "Usage: cloudsync-native configure ROOT STATE SHARE"
    );
}
