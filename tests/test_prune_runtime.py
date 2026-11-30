"""Exercise pruning only against small, compiler-produced temporary rootfs trees."""
import copy
import hashlib
import importlib.util
import os
from pathlib import Path
import shutil
import stat
import subprocess
import tempfile
import unittest


MODULE = Path(__file__).resolve().parents[1] / "tools/prune_runtime.py"
spec = importlib.util.spec_from_file_location("prune_runtime", MODULE)
prune = importlib.util.module_from_spec(spec)
spec.loader.exec_module(prune)


@unittest.skipUnless(shutil.which("gcc") and shutil.which("cp"), "gcc and cp are required")
class PruneTests(unittest.TestCase):
    def setUp(self):
        self.temp = tempfile.TemporaryDirectory()
        self.addCleanup(self.temp.cleanup)
        self.work = Path(self.temp.name)
        self.root = self.work / "source"
        for directory in ("usr/lib", "app", "plugins"):
            (self.root / directory).mkdir(parents=True)
        (self.root / "lib").symlink_to("/usr/lib", target_is_directory=True)
        keep = self.build("usr/lib/libkeep.so.1.0", "int keep(void) { return 1; }", "-Wl,-soname,libkeep.so.1")
        (self.root / "usr/lib/libkeep.so.1").symlink_to("libkeep.so.1.0")
        self.build("app/entry.so", "extern int keep(void); int entry(void) { return keep(); }", str(keep), "-Wl,-rpath,/usr/lib")
        self.build("usr/lib/libunused.so.1.0", "int unused(void) { return 2; }")
        (self.root / "usr/lib/libunused.so.1").symlink_to("libunused.so.1.0")
        self.build("plugins/liboptional.so", "int optional(void) { return 3; }")
        self.report = prune._elf.audit(self.root, ["/app/entry.so"])
        self.output = self.work / "output"

    def build(self, name, source, *flags):
        target = self.root / name
        cfile = self.work / (target.name + ".c")
        cfile.write_text(source)
        subprocess.run(["gcc", "-shared", "-fPIC", "-nostdlib", str(cfile), *flags, "-o", str(target)],
                       check=True, capture_output=True)
        return target

    def snapshot(self):
        result = {}
        for folder, directories, files in os.walk(self.root, followlinks=False):
            for name in directories + files:
                path = Path(folder) / name
                info = path.lstat()
                content = None
                if stat.S_ISLNK(info.st_mode):
                    content = os.readlink(path)
                elif stat.S_ISREG(info.st_mode):
                    content = hashlib.sha256(path.read_bytes()).hexdigest()
                result[path.relative_to(self.root).as_posix()] = (info.st_mode, info.st_uid, info.st_gid, content)
        return result

    def test_dry_run_never_creates_output_and_apply_only_changes_copy(self):
        original = self.snapshot()
        plan = prune.prune_copy(self.root, self.output, self.report)
        self.assertFalse(plan["applied"])
        self.assertTrue(plan["experimental"] and plan["static_only"])
        self.assertFalse(plan["safe_to_prune"])
        self.assertFalse(self.output.exists())
        self.assertEqual({item["path"] for item in plan["remove"]},
                         {"/usr/lib/libunused.so.1.0", "/usr/lib/libunused.so.1"})
        applied = prune.prune_copy(self.root, self.output, self.report, apply=True)
        self.assertTrue(applied["applied"])
        self.assertEqual(self.snapshot(), original)
        self.assertFalse((self.output / "usr/lib/libunused.so.1.0").exists())
        self.assertFalse(os.path.lexists(self.output / "usr/lib/libunused.so.1"))
        self.assertTrue((self.output / "usr/lib/libkeep.so.1.0").is_file())
        self.assertTrue((self.output / "usr/lib/libkeep.so.1").is_symlink())
        self.assertTrue((self.output / "plugins/liboptional.so").is_file())
        self.assertEqual(os.readlink(self.output / "lib"), "/usr/lib")

    def test_changed_elf_digest_and_alias_are_rejected(self):
        candidate = self.root / "usr/lib/libunused.so.1.0"
        original = candidate.read_bytes()
        candidate.write_bytes(original + b"changed")
        with self.assertRaises(prune.PruneError):
            prune.prune_copy(self.root, self.output, self.report, apply=True)
        self.assertFalse(self.output.exists())
        candidate.write_bytes(original)
        alias = self.root / "usr/lib/libunused.so.1"
        alias.unlink()
        alias.symlink_to("libkeep.so.1.0")
        with self.assertRaises(prune.PruneError):
            prune.prune_copy(self.root, self.output, self.report)

    def test_report_paths_and_incomplete_inventory_fail_closed(self):
        for field in ("unreferenced_candidates", "required", "required_symlinks", "entry_points"):
            changed = copy.deepcopy(self.report)
            changed[field].append("/usr/lib/../../host.so")
            with self.subTest(field=field), self.assertRaises(prune.PruneError):
                prune.prune_copy(self.root, self.output, changed, apply=True)
        incomplete = copy.deepcopy(self.report)
        del incomplete["inventory"]["/plugins/liboptional.so"]
        with self.assertRaises(prune.PruneError):
            prune.prune_copy(self.root, self.output, incomplete)
        for field in ("unresolved", "missing_roots", "parse_errors"):
            changed = copy.deepcopy(self.report)
            changed[field] = [{"path": "/missing"}]
            with self.subTest(field=field), self.assertRaises(prune.PruneError):
                prune.prune_copy(self.root, self.output, changed)
        self.assertFalse(self.output.exists())

    def test_literal_bracket_elf_is_an_inventory_path_not_a_glob(self):
        (self.root / "usr/bin").mkdir()
        self.build("usr/bin/[", "int literal_name(void) { return 4; }")
        report = prune._elf.audit(self.root, ["/app/entry.so"])
        self.assertIn("/usr/bin/[", report["inventory"])
        plan = prune.prune_copy(self.root, self.output, report)
        self.assertFalse(self.output.exists())
        self.assertIn("/usr/bin/[", {item["path"] for item in plan["retained_candidates"]})
        self.assertNotIn("/usr/bin/[", {item["path"] for item in plan["remove"]})

    def test_outside_alias_and_required_symlink_pin_keep_candidate(self):
        alias = self.root / "plugins/external-alias.so"
        alias.symlink_to("/usr/lib/libunused.so.1.0")
        report = prune._elf.audit(self.root, ["/app/entry.so"])
        plan = prune.prune_copy(self.root, self.output, report, apply=True)
        self.assertEqual(plan["remove"], [])
        self.assertTrue((self.output / "usr/lib/libunused.so.1.0").is_file())
        self.assertEqual(os.readlink(self.output / "plugins/external-alias.so"), "/usr/lib/libunused.so.1.0")
        alias.unlink()
        pinned = copy.deepcopy(self.report)
        pinned["required_symlinks"].append("/usr/lib/libunused.so.1")
        plan = prune.prune_copy(self.root, self.work / "other", pinned)
        self.assertEqual(plan["remove"], [])
        # Even a forged candidate list cannot turn a required library into a deletion.
        pinned["unreferenced_candidates"].append("/usr/lib/libkeep.so.1.0")
        plan = prune.prune_copy(self.root, self.work / "other", pinned)
        self.assertEqual(plan["remove"], [])

    def test_new_output_required_and_nested_paths_refused(self):
        for target in (self.root, self.root / "nested", self.work):
            with self.subTest(target=target), self.assertRaises(prune.PruneError):
                prune.prune_copy(self.root, target, self.report, apply=True)
        self.output.mkdir()
        marker = self.output / "keep"
        marker.write_text("preexisting")
        with self.assertRaises(prune.PruneError):
            prune.prune_copy(self.root, self.output, self.report, apply=True)
        self.assertEqual(marker.read_text(), "preexisting")

    def test_absolute_links_stay_virtual_and_relative_escape_is_rejected(self):
        sentinel = self.work / "host-sentinel"
        sentinel.write_text("must remain unchanged")
        alias = self.root / "plugins/host-absolute"
        alias.symlink_to(sentinel)
        report = prune._elf.audit(self.root, ["/app/entry.so"])
        prune.prune_copy(self.root, self.output, report, apply=True)
        self.assertEqual(os.readlink(self.output / "plugins/host-absolute"), str(sentinel))
        self.assertEqual(sentinel.read_text(), "must remain unchanged")
        alias.unlink()
        alias.symlink_to("../../../host-sentinel")
        with self.assertRaises(prune.PruneError):
            prune.prune_copy(self.root, self.work / "rejected", self.report, apply=True)
        self.assertFalse((self.work / "rejected").exists())


if __name__ == "__main__":
    unittest.main()
