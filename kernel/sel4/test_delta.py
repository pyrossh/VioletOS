"""Host tests for delta.py, the checks of the kernel against upstream (make test-unit): milliseconds, no
kernel tree needed. aarch64/test_delta64.py has the real manifest's."""
import hashlib
import io
from pathlib import Path
import sys
import tarfile
import tempfile
import unittest

HERE = Path(__file__).resolve().parent
sys.path.insert(0, str(HERE))
import delta


def sha(data):
    return hashlib.sha256(data).hexdigest()


class Tree(unittest.TestCase):
    MANIFEST = {"changed": {"src/a.c": {}}, "added": {"src/plat/new.S": {}}}

    def pristine(self):
        return {"src/a.c": sha(b"a"), "src/b.c": sha(b"b"), "tools/t.py": sha(b"t"), "inc": "link:src"}

    def tree(self):
        return {**self.pristine(), "src/a.c": sha(b"a patched"), "src/plat/new.S": sha(b"new")}

    def test_exact_delta_passes(self):
        self.assertEqual(delta.tree_errors(self.MANIFEST, self.pristine(), self.tree()), [])

    def test_every_unlisted_difference_is_reported(self):
        cases = {
            "upstream file changed but not listed: src/b.c": {**self.tree(), "src/b.c": sha(b"b backdoor")},
            "file added to the kernel tree but not listed: src/evil.c": {**self.tree(), "src/evil.c": sha(b"x")},
            "listed as changed but identical to upstream (or missing): src/a.c": {**self.tree(), "src/a.c": sha(b"a")},
            "upstream file changed but not listed: inc": {**self.tree(), "inc": "link:elsewhere"},
        }
        for message, tree in cases.items():
            self.assertEqual(delta.tree_errors(self.MANIFEST, self.pristine(), tree), [message])
        missing = self.tree()
        del missing["src/plat/new.S"], missing["tools/t.py"]
        self.assertEqual(delta.tree_errors(self.MANIFEST, self.pristine(), missing),
                         ["listed as added but absent (or present upstream): src/plat/new.S", "upstream file removed: tools/t.py"])

    def test_archive_and_tree_hashing_agree(self):
        with tempfile.TemporaryDirectory() as directory:
            d = Path(directory)
            archive = d / "up.tar.gz"
            with tarfile.open(archive, "w:gz") as tar:
                for name, data in [("seL4-x/src/a.c", b"a"), ("seL4-x/src/b.c", b"b"), ("seL4-x/tools/t.py", b"t")]:
                    info = tarfile.TarInfo(name)
                    info.size = len(data)
                    tar.addfile(info, io.BytesIO(data))
                link = tarfile.TarInfo("seL4-x/inc")
                link.type, link.linkname = tarfile.SYMTYPE, "src"
                tar.addfile(link)
            pristine = delta.archive_hashes(archive)
            self.assertEqual(pristine, self.pristine())
            tree = d / "tree"
            with tarfile.open(archive) as tar:
                tar.extractall(d)
            (d / "seL4-x").rename(tree)
            self.assertEqual(delta.tree_hashes(tree), pristine)
            (tree / "src/a.c").write_bytes(b"a patched")
            (tree / "src/plat").mkdir()
            (tree / "src/plat/new.S").write_bytes(b"new")
            # Byte-code caches from the kernel's Python tools are not kernel source.
            (tree / "tools/__pycache__").mkdir()
            (tree / "tools/__pycache__/t.cpython-312.pyc").write_bytes(b"cache")
            self.assertEqual(delta.tree_errors(self.MANIFEST, pristine, delta.tree_hashes(tree)), [])
            (tree / "src/a.c.orig").write_bytes(b"a")
            self.assertEqual(delta.tree_errors(self.MANIFEST, pristine, delta.tree_hashes(tree)),
                             ["file added to the kernel tree but not listed: src/a.c.orig"])


class Content(unittest.TestCase):
    """A listed file must hold exactly what its patch, script or source produces."""

    UPSTREAM = {"src/a.c": b"one\ntwo\nthree\n", "src/b.c": b"b\n", "tools/rules.yml": b"rule: 1\n",
                "include/board/constants.h": b"#define N 1\n"}
    PATCH = "--- a/src/a.c\n+++ b/src/a.c\n@@ -1,3 +1,4 @@\n one\n+patched\n two\n three\n"
    SCRIPT = ("import sys, pathlib\np = pathlib.Path(sys.argv[1]) / 'tools/rules.yml'\n"
              "t = p.read_text()\nif 'ours' not in t: p.write_text(t + 'rule: ours\\n')\n")

    def setUp(self):
        self.scratch = tempfile.TemporaryDirectory()
        d = Path(self.scratch.name)
        self.repo, self.tree, self.archive = d / "repo", d / "tree", d / "up.tar.gz"
        with tarfile.open(self.archive, "w:gz") as tar:
            for name, data in self.UPSTREAM.items():
                info = tarfile.TarInfo("seL4-x/" + name)
                info.size = len(data)
                tar.addfile(info, io.BytesIO(data))
        (self.repo / "board").mkdir(parents=True)
        (self.repo / "board/a.patch").write_text(self.PATCH)
        (self.repo / "board/rules.py").write_text(self.SCRIPT)
        (self.repo / "board/new.S").write_text("stub\n")
        self.manifest = {
            "changed": {"src/a.c": {"from": "board/a.patch"}, "tools/rules.yml": {"from": "board/rules.py"}},
            "added": {"src/plat/new.S": {"from": "board/new.S"},
                      "include/ours/constants.h": {"copy_of": "include/board/constants.h"},
                      "src/plat/base.dts": {"from": "board/new.S", "handset": {"factory_boot_sha256": "f" * 64}}},
        }
        # The tree as the build prepares it.
        with tarfile.open(self.archive) as tar:
            tar.extractall(d)
        (d / "seL4-x").rename(self.tree)
        (self.tree / "src/a.c").write_bytes(b"one\npatched\ntwo\nthree\n")
        (self.tree / "tools/rules.yml").write_bytes(b"rule: 1\nrule: ours\n")
        for name, data in [("src/plat/new.S", b"stub\n"), ("src/plat/base.dts", b"stub\n"),
                           ("include/ours/constants.h", self.UPSTREAM["include/board/constants.h"])]:
            (self.tree / name).parent.mkdir(parents=True, exist_ok=True)
            (self.tree / name).write_bytes(data)

    def tearDown(self):
        self.scratch.cleanup()

    def errors(self, derived=None):
        expected = delta.expected_hashes(self.manifest, self.archive, self.repo, derived)
        return delta.tree_errors(self.manifest, delta.archive_hashes(self.archive), delta.tree_hashes(self.tree), expected)

    def test_the_prepared_tree_passes(self):
        self.assertEqual(self.errors(), [])
        # Without the content check, the same call as before.
        self.assertEqual(delta.tree_errors(self.manifest, delta.archive_hashes(self.archive), delta.tree_hashes(self.tree)), [])

    def test_an_extra_edit_in_a_listed_file_is_reported(self):
        # The reviewers' cases: one more hunk in a patched file, and a hand
        # edit in a file the idempotent script would leave alone. Both files
        # are "listed as changed", which used to be enough.
        cases = [
            ("src/a.c", b"one\npatched\ntwo\nthree\nbackdoor\n", "board/a.patch"),
            ("tools/rules.yml", b"rule: 1\nrule: ours\nrule: theirs\n", "board/rules.py"),
            ("src/plat/new.S", b"stub\nsmc #0\n", "board/new.S"),
            ("include/ours/constants.h", b"#define N 2\n", "include/board/constants.h"),
            ("src/plat/base.dts", b"other\n", "board/new.S"),
        ]
        for path, content, origin in cases:
            good = (self.tree / path).read_bytes()
            (self.tree / path).write_bytes(content)
            listed = "changed" if path in self.manifest["changed"] else "added"
            self.assertEqual(self.errors(), [f"listed as {listed} but its content is not what {origin} produces: {path}"])
            # The old check saw nothing wrong with any of them.
            self.assertEqual(delta.tree_errors(self.manifest, delta.archive_hashes(self.archive), delta.tree_hashes(self.tree)), [])
            (self.tree / path).write_bytes(good)
        self.assertEqual(self.errors(), [])

    def test_a_derived_file_is_what_the_build_says_and_nothing_else(self):
        (self.tree / "src/plat/base.dts").write_bytes(b"from the factory image\n")
        self.assertEqual(len(self.errors()), 1)
        self.assertEqual(self.errors({"src/plat/base.dts": sha(b"from the factory image\n")}), [])
        self.assertEqual(len(self.errors({"src/plat/base.dts": sha(b"something else\n")})), 1)
        # An entry that names no origin at all cannot be checked, and says so.
        self.manifest["added"]["src/plat/new.S"] = {}
        self.assertEqual(self.errors({"src/plat/base.dts": sha(b"from the factory image\n")}),
                         ["listed as added but nothing says what it must contain: src/plat/new.S"])

    def test_a_patch_that_no_longer_applies_stops_the_check(self):
        (self.repo / "board/a.patch").write_text(self.PATCH.replace(" two", " 2"))
        with self.assertRaisesRegex(SystemExit, "does not apply"):
            self.errors()


class Configuration(unittest.TestCase):
    """The build's configuration against the nearest verified one."""
    INCLUDE = """
set(KernelSel4Arch "aarch64" CACHE STRING "")
set(KernelFastpath OFF CACHE BOOL "")
set(KernelVerificationBuild ON CACHE BOOL "")
set(KernelNumDomains 16 CACHE STRING "")
set(KernelMaxNumNodes "1" CACHE STRING "")
"""
    CONFIG = """
include(${CMAKE_CURRENT_LIST_DIR}/include/AARCH64_verified_include.cmake)
set(KernelPlatform "imx8mm-evk" CACHE STRING "")
set(KernelFastpath ON CACHE BOOL "" FORCE)
"""
    CACHE = """
// a comment
KernelSel4Arch:STRING=aarch64
KernelFastpath:BOOL=ON
KernelVerificationBuild:BOOL=OFF
KernelNumDomains:STRING=1
KernelMaxNumNodes:STRING=1
KernelPlatform:STRING=ellis
KernelArmExportVCNTUser:BOOL=ON
"""

    def manifest(self):
        return {"verified_configuration": False, "options": {"KernelArmExportVCNTUser": {}}, "nearest_verified": {
            "config": "configs/AARCH64_imx8mm_verified.cmake",
            "differences": {
                "KernelPlatform": {"verified": "imx8mm-evk", "violetos": "ellis", "proof": "p"},
                "KernelVerificationBuild": {"verified": "ON", "violetos": "OFF", "proof": "p"},
                "KernelNumDomains": {"verified": "16", "violetos": "1", "proof": "p"}},
            "beyond": {"KernelArmExportVCNTUser": "ON"},
            "build_variants": {"KernelMaxNumNodes": "more cores"}}}

    def errors(self, manifest=None, cache=None):
        verified = delta.verified_settings([self.INCLUDE, self.CONFIG])
        return delta.configuration_errors(manifest or self.manifest(), verified, delta.cache_settings(cache or self.CACHE))

    def test_parsing(self):
        verified = delta.verified_settings([self.INCLUDE, self.CONFIG])
        # A later file's setting wins (FORCE), quoted or not.
        self.assertEqual(verified, {"KernelSel4Arch": "aarch64", "KernelFastpath": "ON",
                                    "KernelVerificationBuild": "ON", "KernelNumDomains": "16", "KernelMaxNumNodes": "1",
                                    "KernelPlatform": "imx8mm-evk"})
        self.assertEqual(delta.cache_settings(self.CACHE)["KernelNumDomains"], "1")

    def test_the_recorded_differences_and_no_others(self):
        self.assertEqual(self.errors(), [])
        # An option that drifts from the verified value without being listed.
        drift = self.errors(cache=self.CACHE.replace("Fastpath:BOOL=ON", "Fastpath:BOOL=OFF"))
        self.assertEqual(len(drift), 1)
        self.assertIn("not listed under nearest_verified", drift[0])
        gone = self.errors(cache=self.CACHE.replace("KernelSel4Arch:STRING=aarch64\n", ""))
        self.assertIn("KernelSel4Arch is absent", gone[0])
        # A listed difference that is no longer what the build does, or no longer a difference.
        self.assertIn("delta.json says OFF", self.errors(cache=self.CACHE.replace("VerificationBuild:BOOL=OFF", "VerificationBuild:BOOL=ON"))[0])
        m = self.manifest()
        m["nearest_verified"]["differences"]["KernelSel4Arch"] = {"verified": "aarch64", "violetos": "aarch64", "proof": "p"}
        self.assertIn("is aarch64 in both", self.errors(m)[0])
        # Upstream changing the verified configuration under a recorded difference.
        m = self.manifest()
        m["nearest_verified"]["differences"]["KernelNumDomains"]["verified"] = "8"
        self.assertIn("sets 16, delta.json says 8", self.errors(m)[0])
        m = self.manifest()
        m["nearest_verified"]["differences"]["KernelPrinting"] = {"verified": "ON", "violetos": "OFF", "proof": "p"}
        self.assertIn("does not set it", self.errors(m)[0])
        m = self.manifest()
        del m["nearest_verified"]["differences"]["KernelPlatform"]["proof"]
        self.assertIn("proofs", self.errors(m)[0])

    def test_options_beyond_the_verified_file_and_build_variants(self):
        self.assertIn("KernelArmExportVCNTUser is OFF", self.errors(cache=self.CACHE.replace("VCNTUser:BOOL=ON", "VCNTUser:BOOL=OFF"))[0])
        m = self.manifest()
        m["nearest_verified"]["beyond"]["KernelNumDomains"] = "1"
        self.assertTrue(any("sets it" in e for e in self.errors(m)))
        # VIOLET_CORES=4: allowed, because the manifest says what it means.
        self.assertEqual(self.errors(cache=self.CACHE.replace("MaxNumNodes:STRING=1", "MaxNumNodes:STRING=4")), [])
        m = self.manifest()
        del m["nearest_verified"]["build_variants"]
        self.assertIn("KernelMaxNumNodes is 4", self.errors(m, self.CACHE.replace("MaxNumNodes:STRING=1", "MaxNumNodes:STRING=4"))[0])
        m = self.manifest()
        m["verified_configuration"] = True
        self.assertIn("verified_configuration: false", self.errors(m)[0])
        self.assertTrue(delta.configuration_errors(self.manifest(), {}, delta.cache_settings(self.CACHE)))

class Smc(unittest.TestCase):
    LISTING = """
ffffff8040014238 <moto_emi_call>:
ffffff8040014238: 2a0303e4     \tmov\tw4, w3
ffffff8040014258: d4000003     \tsmc\t#0
ffffff804001425c: d65f03c0     \tret
ffffff8040014260: c200050b     \t.word\t0xc200050b

ffffff8040014300 <handleSyscall>:
ffffff8040014300: a9bf7bfd     \tstp\tx29, x30, [sp, #-0x10]!
"""

    def test_listed_stubs_pass_and_any_other_site_fails(self):
        manifest = {"smc": {"functions": ["moto_emi_call"]}}
        self.assertEqual(delta.smc_sites(self.LISTING), {"moto_emi_call"})
        self.assertEqual(delta.smc_errors(manifest, self.LISTING), [])
        elsewhere = self.LISTING + "ffffff8040014304: d4000003     \tsmc\t#0\n"
        self.assertEqual(delta.smc_errors(manifest, elsewhere), ["SMC instruction outside the listed stubs: in handleSyscall"])
        manifest["smc"]["functions"] = []
        self.assertEqual(delta.smc_errors(manifest, self.LISTING), ["SMC instruction outside the listed stubs: in moto_emi_call"])


if __name__ == "__main__":
    unittest.main()
