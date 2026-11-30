import copy
import gzip
import hashlib
import importlib.util
import json
from pathlib import Path
import shutil
import subprocess
import tempfile
import unittest
from unittest.mock import patch

ROOT = Path(__file__).resolve().parents[1]
spec = importlib.util.spec_from_file_location("ui_manifest", ROOT / "tools/ui_manifest.py")
ui = importlib.util.module_from_spec(spec)
spec.loader.exec_module(ui)


def synthetic_config():
    return {"dscs_package.js": {ui.APP_ID: {
        "type": "app", "version": ui.SUPPORTED_VERSION,
        "appWindow": "SYNO.SDS.DSCloudSync.View.MainWindow",
        "depend": ["Fixture.Library"], "title": "Cloud Sync",
    }, "Fixture.Library": {"depend": []}}}


class StandalonePatchTests(unittest.TestCase):
    def setUp(self):
        self.temporary = tempfile.TemporaryDirectory(prefix="ui-manifest-")
        self.app = Path(self.temporary.name)
        self.original = synthetic_config()
        self.before = ui.canonical_json(self.original)
        (self.app / "config").write_bytes(self.before)
        self.expected = ui.sha256(self.before)
        self.hash_patch = patch.object(ui, "CONFIG_SEMANTIC_SHA256", self.expected)
        self.hash_patch.start()

    def tearDown(self):
        self.hash_patch.stop()
        self.temporary.cleanup()

    def test_adds_only_allowed_field_and_is_idempotent(self):
        receipt = ui.patch_cloudsync_standalone(self.app)
        after = json.loads((self.app / "config").read_text())
        expected = copy.deepcopy(self.original)
        expected["dscs_package.js"][ui.APP_ID]["allowStandalone"] = True
        self.assertEqual(after, expected)
        self.assertTrue(receipt["changed"])
        current = (self.app / "config").read_bytes()
        self.assertFalse(ui.patch_cloudsync_standalone(self.app)["changed"])
        self.assertEqual((self.app / "config").read_bytes(), current)

    def test_updates_existing_gzip_with_deterministic_header(self):
        (self.app / "config.gz").write_bytes(gzip.compress(self.before))
        receipt = ui.patch_cloudsync_standalone(self.app)
        encoded = (self.app / "config.gz").read_bytes()
        self.assertTrue(receipt["compressed_config_updated"])
        self.assertEqual(encoded[4:8], b"\0" * 4)
        self.assertEqual(gzip.decompress(encoded), (self.app / "config").read_bytes())

    def test_stale_gzip_is_rejected_before_mutating_config(self):
        (self.app / "config.gz").write_bytes(gzip.compress(b'{}'))
        with self.assertRaisesRegex(ValueError, "disagrees"):
            ui.patch_cloudsync_standalone(self.app)
        self.assertEqual((self.app / "config").read_bytes(), self.before)

    def test_unknown_version_and_changed_metadata_are_rejected(self):
        for key, value in [("version", "2.7.4"), ("type", "standalone"), ("appWindow", "Other.Window"),
                           ("depend", []), ("allowStandalone", False), ("title", "changed")]:
            changed = copy.deepcopy(self.original)
            changed["dscs_package.js"][ui.APP_ID][key] = value
            encoded = ui.canonical_json(changed)
            (self.app / "config").write_bytes(encoded)
            with self.subTest(key=key), self.assertRaises(ValueError):
                ui.patch_cloudsync_standalone(self.app)
            self.assertEqual((self.app / "config").read_bytes(), encoded)

    def test_duplicate_keys_and_symlinks_are_rejected(self):
        (self.app / "config").write_bytes(b'{"a":1,"a":2}')
        with self.assertRaisesRegex(ValueError, "duplicate"):
            ui.patch_cloudsync_standalone(self.app)
        (self.app / "original").write_bytes(self.before)
        (self.app / "config").unlink()
        (self.app / "config").symlink_to(self.app / "original")
        with self.assertRaisesRegex(ValueError, "regular file"):
            ui.patch_cloudsync_standalone(self.app)


class ManifestTests(unittest.TestCase):
    def test_declared_and_same_file_dependencies_and_missing_symbols(self):
        with tempfile.TemporaryDirectory(prefix="ui-graph-") as temporary:
            root = Path(temporary) / "dsm"
            modules = root / "usr/syno/synoman/webman/modules"
            module = modules / "Chooser"
            module.mkdir(parents=True)
            app = Path(temporary) / "app"
            app.mkdir()
            (app / "config").write_text(json.dumps({"entry.js": {
                "App.Main": {"depend": ["Chooser.Main"]},
                "App.Companion": {"depend": ["Missing.Helper"]},
            }}))
            (app / "entry.js").write_text('Ext.define("Missing.Helper",{});SYNO.SDS.AppLaunch("Other.App");Ext.getClassByName(variable);')
            (module / "config").write_text(json.dumps({"chooser.js": {"Chooser.Main": []}}))
            (module / "chooser.js").write_text('/* synthetic fixture */')
            report = ui.build_ui_manifest(root, app, ["App.Main"])
            symbols = {entry["symbol"] for entry in report["symbols"]}
            self.assertEqual(symbols, {"App.Main", "App.Companion", "Chooser.Main", "Missing.Helper"})
            self.assertEqual(len(report["script_files"]), 2)
            self.assertEqual(report["unresolved_declared_symbols"], ["Missing.Helper"])
            self.assertEqual(report["unregistered_but_defined_in_selected_scripts"][0]["symbol"], "Missing.Helper")
            self.assertFalse(report["safe_for_automatic_asset_pruning"])
            self.assertEqual(report["literal_dynamic_calls"][0]["symbol"], "Other.App")
            self.assertEqual(len(report["computed_dynamic_calls"]), 1)

    def test_rejects_parent_traversal_in_app_config(self):
        with tempfile.TemporaryDirectory(prefix="ui-path-") as temporary:
            root = Path(temporary) / "dsm"
            (root / "usr/syno/synoman/webman/modules").mkdir(parents=True)
            app = Path(temporary) / "app"
            app.mkdir()
            (app / "config").write_text('{"../escape.js":{"App.Main":{}}}')
            with self.assertRaisesRegex(ValueError, "script declaration"):
                ui.build_ui_manifest(root, app, ["App.Main"])

    def test_function_extraction_is_balanced_and_unique(self):
        source = 'A.run=function(x){const s="}";if(x){return `{${x}}`;}/* } */return 1;},A.next=function(){};'
        function = ui.extract_assigned_function(source, "A.run")
        self.assertTrue(function.startswith("function(x){"))
        self.assertTrue(function.endswith("return 1;}"))
        self.assertNotIn("A.next", function)
        with self.assertRaises(ValueError):
            ui.extract_assigned_function(source + source, "A.run")


class EntryBehaviorTests(unittest.TestCase):
    @unittest.skipUnless(shutil.which("node"), "Node is required for the isolated frontend branch tests")
    def test_independent_behavior_fixture(self):
        result = subprocess.run(["node", str(ROOT / "tests/test_entry.mjs")], capture_output=True, text=True, timeout=10)
        self.assertEqual(result.returncode, 0, result.stdout + result.stderr)
        self.assertIn("independent behavior fixture", result.stdout)

    def test_exact_official_config_on_local_verified_input(self):
        source = ROOT / ".tmp/spk-2721/package/app/config"
        if not source.exists():
            self.skipTest("official Cloud Sync input is not included in the source bundle")
        self.assertEqual(ui.sha256(source.read_bytes()), ui.CONFIG_FILE_SHA256)
        with tempfile.TemporaryDirectory(prefix="ui-vendor-") as temporary:
            target = Path(temporary)
            shutil.copy2(source, target / "config")
            receipt = ui.patch_cloudsync_standalone(target)
            self.assertTrue(receipt["changed"])
            patched = ui.load_json((target / "config").read_bytes())
            patched["dscs_package.js"][ui.APP_ID].pop("allowStandalone")
            self.assertEqual(patched, ui.load_json(source.read_bytes()))

    @unittest.skipUnless(shutil.which("node"), "Node is required for the isolated frontend branch tests")
    def test_real_verified_vendor_init_and_standalone_functions(self):
        source = ROOT / ".tmp/dsm73/rootfs/usr/syno/synoman/webman/sds/dist/dsm.sds.bundle.js"
        if not source.exists():
            self.skipTest("official DSM input is not included in the source bundle")
        raw = source.read_bytes()
        self.assertEqual(ui.sha256(raw), ui.DSM_SDS_SHA256)
        text = raw.decode()
        functions = {
            "init": ui.extract_assigned_function(text, "SYNO.SDS.init"),
            "standalone": ui.extract_assigned_function(text, "SYNO.SDS.initStandaloneDesktop"),
            "source": "verified DSM DS223 7.3.2-86009 bundle; isolated functions, mocked framework",
        }
        result = subprocess.run(["node", str(ROOT / "tests/test_entry.mjs"), "--source-stdin"],
                                input=json.dumps(functions), capture_output=True, text=True, timeout=10)
        self.assertEqual(result.returncode, 0, result.stdout + result.stderr)
        self.assertIn("verified DSM", result.stdout)


if __name__ == "__main__":
    unittest.main(verbosity=2)
