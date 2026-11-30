"""Compile small real ELFs; verify resolution without executing any target."""
import importlib.util
import json
from pathlib import Path
import shutil
import struct
import subprocess
import sys
import tempfile
import unittest


MODULE = Path(__file__).resolve().parents[1] / "tools/elf_audit.py"
spec = importlib.util.spec_from_file_location("elf_audit", MODULE)
elf_audit = importlib.util.module_from_spec(spec)
spec.loader.exec_module(elf_audit)


@unittest.skipUnless(shutil.which("gcc"), "gcc is required for real ELF fixtures")
class AuditTests(unittest.TestCase):
    def setUp(self):
        self.temp = tempfile.TemporaryDirectory()
        self.addCleanup(self.temp.cleanup)
        self.work = Path(self.temp.name)
        self.root = self.work / "root"
        for name in ("usr/lib", "app", "plugins"):
            (self.root / name).mkdir(parents=True)
        (self.root / "lib").symlink_to("/usr/lib", target_is_directory=True)
        self.leaf = self.build("usr/lib/libleaf.so.1.0", "int leaf(void) { return 42; }", "-Wl,-soname,libleaf.so.1")
        (self.root / "usr/lib/libleaf.so.1").symlink_to("libleaf.so.1.0")
        self.bridge = self.build("app/libbridge.so", "extern int leaf(void); int bridge(void) { return leaf(); }",
                                 str(self.leaf), "-Wl,-rpath,$ORIGIN/../lib")
        self.plugin = self.build("plugins/libplugin.so", "int plugin(void) { return 7; }")

    def build(self, name, source, *flags):
        destination = self.root / name
        destination.parent.mkdir(parents=True, exist_ok=True)
        cfile = self.work / (destination.name + ".c")
        cfile.write_text(source)
        subprocess.run(["gcc", "-shared", "-fPIC", "-nostdlib", str(cfile), *flags,
                        "-o", str(destination)], check=True, capture_output=True)
        return destination

    def test_metadata_and_import_export_symbols(self):
        info = elf_audit.read_elf(self.bridge, symbols=True)
        self.assertEqual(info["needed"], ["libleaf.so.1"])
        self.assertEqual(info["runpath"], ["$ORIGIN/../lib"])
        self.assertIn("leaf", [item["name"] for item in info["imports"]])
        self.assertIn("bridge", [item["name"] for item in info["exports"]])
        self.assertEqual(len(info["sha256"]), 64)

    def test_chroot_absolute_directory_link_and_soname_chain(self):
        report = elf_audit.audit(self.root, ["/app/libbridge.so"])
        self.assertEqual(report["unresolved"], [])
        self.assertEqual(report["required"], ["/app/libbridge.so", "/usr/lib/libleaf.so.1.0"])
        self.assertIn("/lib", report["required_symlinks"])
        self.assertIn("/usr/lib/libleaf.so.1", report["required_symlinks"])
        self.assertEqual(report["unreferenced_candidates"], ["/plugins/libplugin.so"])
        self.assertFalse(report["safe_to_prune"])

    def test_explicit_dlopen_roots_are_retained(self):
        report = elf_audit.audit(self.root, ["/app/libbridge.so"], ["/plugins/*.so"])
        self.assertIn("/plugins/libplugin.so", report["required"])
        self.assertEqual(report["unreferenced_candidates"], [])
        missing = elf_audit.audit(self.root, ["/app/libbridge.so"], ["/missing/*.so"])
        self.assertEqual(len(missing["missing_roots"]), 1)

    def test_missing_dependency_and_strict_exit(self):
        self.leaf.unlink()
        result = subprocess.run([sys.executable, str(MODULE), "--rootfs", str(self.root),
                                 "--entry", "/app/libbridge.so", "--strict"],
                                capture_output=True, text=True)
        self.assertEqual(result.returncode, 2)
        report = json.loads(result.stdout)
        self.assertEqual(report["unresolved"][0]["name"], "libleaf.so.1")
        self.assertNotIn("/usr/lib/libleaf.so.1.0", report["required"])

    def test_profile_cli_preserves_dynamic_roots(self):
        profile = self.work / "profile.json"
        profile.write_text(json.dumps({"entries": ["/app/libbridge.so"],
                                       "dynamic_roots": ["/plugins/*.so"], "library_dirs": []}))
        result = subprocess.run([sys.executable, str(MODULE), "--rootfs", str(self.root),
                                 "--profile", str(profile), "--strict"], capture_output=True, text=True)
        self.assertEqual(result.returncode, 0, result.stderr)
        self.assertEqual(json.loads(result.stdout)["unreferenced_candidates"], [])

    def test_wrong_architecture_is_not_selected(self):
        data = bytearray(self.leaf.read_bytes())
        order = "<" if data[5] == 1 else ">"
        actual = struct.unpack_from(order + "H", data, 18)[0]
        struct.pack_into(order + "H", data, 18, 183 if actual != 183 else 62)
        self.leaf.write_bytes(data)
        report = elf_audit.audit(self.root, ["/app/libbridge.so"])
        self.assertEqual(report["unresolved"][0]["name"], "libleaf.so.1")

    def test_truncated_elf_is_reported(self):
        self.leaf.write_bytes(self.leaf.read_bytes()[:40])
        report = elf_audit.audit(self.root, ["/app/libbridge.so"])
        self.assertTrue(report["parse_errors"])
        with self.assertRaises(elf_audit.AuditError):
            elf_audit.read_elf(self.leaf)

    def test_sectionless_elf_recovers_symbols_from_dynamic_hash(self):
        original = elf_audit.read_elf(self.bridge, symbols=True)
        data = bytearray(self.bridge.read_bytes())
        order = "<" if data[5] == 1 else ">"
        if data[4] == 2:
            struct.pack_into(order + "Q", data, 40, 0)
            struct.pack_into(order + "HH", data, 60, 0, 0)
        else:
            struct.pack_into(order + "I", data, 32, 0)
            struct.pack_into(order + "HH", data, 48, 0, 0)
        self.bridge.write_bytes(data)
        stripped = elf_audit.read_elf(self.bridge, symbols=True)
        self.assertTrue(stripped["symbol_source"].startswith("PT_DYNAMIC/"))
        self.assertEqual(stripped["imports"], original["imports"])
        self.assertEqual(stripped["exports"], original["exports"])

    def test_absolute_links_never_follow_host_root(self):
        (self.root / "host").symlink_to("/etc")
        fs = elf_audit.RootFS(self.root)
        canonical, target, links = fs.resolve("/host/passwd")
        self.assertEqual(canonical, "/etc/passwd")
        self.assertEqual(target, self.root / "etc/passwd")
        self.assertFalse(target.exists())
        (self.root / "cycle").symlink_to("/cycle")
        with self.assertRaises(elf_audit.AuditError):
            fs.resolve("/cycle")

    def test_rpath_is_inherited_but_runpath_is_direct_only(self):
        root = self.work / "rpath-root"
        root.mkdir()
        self.root = root
        leaf = self.build("opt/deps/libleaf.so", "int leaf(void) { return 1; }", "-Wl,-soname,libleaf.so")
        middle = self.build("opt/deps/libmiddle.so", "extern int leaf(void); int middle(void) { return leaf(); }",
                            str(leaf), "-Wl,-soname,libmiddle.so")
        source = "extern int middle(void); int top(void) { return middle(); }"
        self.build("app/old.so", source, str(middle), "-Wl,--disable-new-dtags,-rpath,/opt/deps")
        self.build("app/new.so", source, str(middle), "-Wl,--enable-new-dtags,-rpath,/opt/deps")
        inherited = elf_audit.audit(root, ["/app/old.so"])
        direct = elf_audit.audit(root, ["/app/new.so"])
        self.assertEqual(inherited["unresolved"], [])
        self.assertEqual([edge["name"] for edge in direct["unresolved"]], ["libleaf.so"])

    def test_interpreter_is_recorded_and_missing_is_reported(self):
        source = self.work / "entry.c"
        source.write_text("void _start(void) { for (;;) {} }")
        target = self.root / "app/program"
        subprocess.run(["gcc", "-nostdlib", str(source), "-Wl,-e,_start",
                        "-Wl,--dynamic-linker=/missing/loader.so", "-o", str(target)],
                       check=True, capture_output=True)
        info = elf_audit.read_elf(target)
        self.assertEqual(info["interpreter"], "/missing/loader.so")
        report = elf_audit.audit(self.root, ["/app/program"])
        self.assertEqual(report["unresolved"][0]["kind"], "PT_INTERP")


if __name__ == "__main__":
    unittest.main()
