"""App manifests as the image build packs them (tools/build_initfs.py) and the
Agent's build wraps them (tools/agent_build.py), for runtime/open/policy.rs.
Part of `make test-unit` (well under a second)."""
import os
import struct
import sys
import tempfile
import unittest
from unittest.mock import patch
from pathlib import Path

ROOT = Path(__file__).resolve().parents[1]
sys.path.insert(0, str(ROOT / "tools"))
import build_initfs  # noqa: E402
import agent_build  # noqa: E402


def folder(base, name, manifest=None):
    d = Path(base) / name
    d.mkdir()
    if manifest is not None:
        (d / "manifest.txt").write_text(manifest)
    return d


class Manifests(unittest.TestCase):
    def test_checked_in_manifests_pass(self):
        # Every manifest in the tree packs, for the image and the test images.
        for top in ["apps/open", "apps/shield-demo", "targets/qemu/open-test-apps", "targets/qemu/memory-test-apps"]:
            apps = [a for a in (ROOT / top).iterdir() if a.is_dir()]
            text = build_initfs.pack_manifests(apps)
            for a in apps:
                self.assertEqual(f"@{a.name}\n" in text, (a / "manifest.txt").exists(), a)
        text = build_initfs.pack_manifests([a for a in (ROOT / "apps/open").iterdir() if a.is_dir()])
        self.assertIn("@settings\ncaps: net wifi-admin system audio-out bluetooth biometrics\ndata: networks relay certificates\n", text)
        self.assertIn("@home\ncaps: net system\n", text)

    def test_phone_workspaces_clone_the_warm_template_without_copying_another_phone(self):
        with tempfile.TemporaryDirectory() as tmp:
            root = Path(tmp)
            template = root / "build/template"
            (template / "target").mkdir(parents=True)
            (template / "target/warm").write_bytes(b"cached")
            relative_sdk = os.path.relpath(ROOT / "apps/lib/violet", template)
            (template / "Cargo.toml").write_text(f'violet = {{ path = "{relative_sdk}" }}')
            legacy = root / "legacy"
            (legacy / "apps/private").mkdir(parents=True)
            (legacy / "apps/private/app.txt").write_text("Owner only")
            one = root / "phones/a/workspace"
            two = root / "phones/b/workspace"
            agent_build.clone_workspace(template, one, legacy=legacy)
            agent_build.clone_workspace(template, two)
            self.assertEqual((one / "apps/private/app.txt").read_text(), "Owner only")
            self.assertFalse((two / "apps/private").exists())
            self.assertIn(str(ROOT / "apps/lib/violet"), (two / "Cargo.toml").read_text())
            (one / "target/warm").write_bytes(b"modified")
            self.assertEqual((two / "target/warm").read_bytes(), b"cached")
            self.assertEqual((template / "target/warm").read_bytes(), b"cached")
            agent_build.clone_workspace(template, one)
            self.assertEqual((one / "target/warm").read_bytes(), b"modified")

    def test_agent_build_rejects_misnamed_capabilities_before_compiling(self):
        for manifest in ["manifest.yaml", "manifest.yml"]:
            with self.subTest(manifest=manifest), tempfile.TemporaryDirectory() as tmp:
                work = Path(tmp)
                app = work / "apps/store"
                app.mkdir(parents=True)
                (app / "Cargo.toml").touch()
                (app / manifest).write_text("caps: net\n")
                with self.assertRaisesRegex(SystemExit, "manifest.txt"):
                    agent_build.build(work, "store")

    def test_app_base_url_comes_from_the_environment_the_app_or_its_deployment(self):
        with tempfile.TemporaryDirectory() as tmp, patch.dict(os.environ):
            os.environ.pop("VIOLET_APP_BASE_URL", None)
            work = Path(tmp)
            app = work / "apps/feed"
            app.mkdir(parents=True)
            self.assertIsNone(agent_build.endpoint_url(work, app, "feed"))
            deployed = "https://a" + "f" * 40 + ".apps.chariots.sh"
            server = work / "servers/feed"
            server.mkdir(parents=True)
            (server / "deployment.json").write_text('{"url": "' + deployed + '", "revision": 2}\n')
            self.assertEqual(agent_build.endpoint_url(work, app, "feed"), deployed)
            shared = "https://a" + "e" * 40 + ".apps.chariots.sh"
            (app / "backend_url.txt").write_text(shared + "\n")
            self.assertEqual(agent_build.endpoint_url(work, app, "feed"), shared)
            os.environ["VIOLET_APP_BASE_URL"] = "https://example.test/alice/feed/"
            self.assertEqual(agent_build.endpoint_url(work, app, "feed"), "https://example.test/alice/feed")
            for bad in ["http://example.test", "https://user@example.test", 'https://example.test/"', "https://example.test/?q"]:
                os.environ["VIOLET_APP_BASE_URL"] = bad
                with self.assertRaisesRegex(SystemExit, "HTTPS"):
                    agent_build.endpoint_url(work, app, "feed")

    def test_a_python_app_is_refused_and_kept(self):
        with tempfile.TemporaryDirectory() as tmp:
            old = Path(tmp) / "python/tally/main.py"
            old.parent.mkdir(parents=True)
            old.write_text("print('hi')\n")
            with self.assertRaisesRegex(SystemExit, "rewrite it as apps/tally"):
                agent_build.build(Path(tmp), "tally")
            self.assertEqual(old.read_text(), "print('hi')\n")

    def test_pack_format(self):
        with tempfile.TemporaryDirectory() as t:
            apps = [folder(t, "b", "caps: net, mic # the microphone\n\n# nothing\n"), folder(t, "a", "caps:\n"), folder(t, "c")]
            self.assertEqual(build_initfs.pack_manifests(apps), "@a\ncaps: \n@b\ncaps: net mic\n")
        # serve: (runtime/open/loopback.rs serve_words) is packed as written,
        # in the form tests/integration's World hands manifest.rs.
        with tempfile.TemporaryDirectory() as t:
            apps = [folder(t, "srv", "caps: net\nserve: apps, lan # loopback and the wildcard\n")]
            self.assertEqual(build_initfs.pack_manifests(apps), "@srv\ncaps: net\nserve: apps lan\n")
        self.assertEqual(build_initfs.read_manifest("serve: lan", "x"), ["serve: lan"])
        for text in ["serve: world", "serve: apps internet", "serves: lan"]:
            with self.assertRaises(SystemExit, msg=text):
                build_initfs.read_manifest(text, "x")

    def test_mistakes_fail_the_build(self):
        bad = ["caps: network", "cap: net", "net", "data: ../agent", "data: .grants", "data: a/b", "data: other", "data: other.keys"]
        for text in bad:
            with self.assertRaises(SystemExit, msg=text):
                build_initfs.read_manifest(text, "x", {"other"})
        self.assertEqual(build_initfs.read_manifest("data: networks relay.saved", "x", {"other"}), ["data: networks relay.saved"])
        # Reserved /tmp names start with '.' (runtime/open/policy.rs path_rule).
        self.assertEqual(build_initfs.read_manifest("tmp: .ota-chunk, .locomo", "x"), ["tmp: .ota-chunk .locomo"])
        for text in ["tmp: plain", "tmp: ./x", "tmp: .a/b", "tmp: ."]:
            with self.assertRaises(SystemExit, msg=text):
                build_initfs.read_manifest(text, "x")
        # why: is kept as written, its commas too (Studio's prompt prints it: sysui.rs manifest_why)
        self.assertEqual(build_initfs.read_manifest("why: Type these figures on it,  then press Enter. # a note", "x"),
                         ["why: Type these figures on it, then press Enter."])
        for text in ["why:", "why: Café au lait", "why: " + "a" * 97]:
            with self.assertRaises(SystemExit, msg=text):
                build_initfs.read_manifest(text, "x")
        text = build_initfs.pack_manifests([a for a in (ROOT / "apps/open").iterdir() if a.is_dir()])
        self.assertIn("@compass\ncaps: location\ndata: lastbook-map.vmap\ntmp: .faceplate-target .faceplate-open\nwhy: It shows the way to water and to places near you.\n", text)

    def test_reserved_tmp_names_are_declared_by_both_ends(self):
        text = build_initfs.pack_manifests([a for a in (ROOT / "apps/open").iterdir() if a.is_dir()])
        self.assertIn("@settings\ncaps: net wifi-admin system audio-out bluetooth biometrics\ndata: networks relay certificates\ntmp: .ota-chunk .faceplate-ask .faceplate-open\n", text)
        def tmp_names(app):
            section = text.split(f"@{app}\n", 1)[1].split("@", 1)[0]
            return {name for line in section.splitlines() if line.startswith("tmp:") for name in line[4:].split()}
        for app in ("agent", "music"):
            self.assertIn(".locomo", tmp_names(app), app)
        for app in ("agent", "home", "music", "store"):
            self.assertIn(".faceplate-ask", tmp_names(app), app)
        # The two ends of the Locomo exchange (the music app's is in sync.rs since d774b54).
        for app, file in (("agent", "locomo.rs"), ("music", "sync.rs")):
            src = (ROOT / f"apps/open/{app}/src/{file}").read_text()
            self.assertNotIn('"/tmp/locomo', src)
            self.assertIn('"/tmp/.locomo.', src)

    def test_envelope(self):
        blob = build_initfs.envelope("caps: net camera # scans codes\n", b"\x7fELF program")
        self.assertTrue(blob.startswith(b"\x7fELF program") and blob.endswith(b"VMF1"))
        n = struct.unpack("<H", blob[-6:-4])[0]
        self.assertEqual(blob[-6 - n:-6], b"caps: net camera\n")
        self.assertEqual(blob[:-6 - n], b"\x7fELF program")
        with self.assertRaises(SystemExit):
            build_initfs.envelope("caps: root", b"")


if __name__ == "__main__":
    unittest.main()
