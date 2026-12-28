#!/usr/bin/env python3
"""Independent Red-Team adversarial verification suite for VioletOS release & CI pipelines.

Covers three invariant classes without touching production R2:
  1. Release guardrails: what a release build refuses, and the USB test image that is never one.
  2. Reproducibility & leak invariants (/Users leaks, deterministic archives, guest cpio scans).
  3. Cache-key soundness & invalidation (CompileCAS C/Rust/ar/headers/link-arg), signing and boot manifests that fail closed.

`--audit-artifacts` also scans the image under build/sel4/qemu-aarch64.
"""
from __future__ import annotations

import argparse
import contextlib
import importlib.util
import io
import os
import re
import stat
import struct
import subprocess
import sys
import tempfile
import time
import unittest
from pathlib import Path
from unittest import mock

TOOLS_DIR = Path(__file__).resolve().parent
REPO_ROOT = TOOLS_DIR.parent
IMG_PACKAGES = REPO_ROOT / "image" / "packages"

sys.path.insert(0, str(TOOLS_DIR))
sys.path.insert(0, str(IMG_PACKAGES))

import boot_manifest  # noqa: E402
import ota_bundle  # noqa: E402
import publish_ota  # noqa: E402
import run_unit_tests as rut  # noqa: E402
import rustc_wrapper  # noqa: E402
import sign as qsign  # noqa: E402
import violet_build_cas as vbc  # noqa: E402

# Set by --audit-artifacts. Without it (make test-unit) nothing under build/ is
# judged: an image left by an older branch would fail a change that is sound.
AUDIT_BUILT_IMAGES = False


USER_PATH_RE = re.compile(rb"(?<![A-Za-z]:)/Users/([A-Za-z0-9._-]+)")


def scan_user_paths(path: Path) -> list[str]:
    """The names in every /Users/NAME path that `path` holds."""
    return sorted({m.decode("ascii", "replace") for m in USER_PATH_RE.findall(path.read_bytes())})


def _read_cpio_newc_entries(cpio_path: Path) -> list[dict]:
    """Parse ASCII newc/crc cpio headers (`070701`/`070702`) for determinism checks."""
    data = cpio_path.read_bytes()
    pos = 0
    entries: list[dict] = []
    while pos + 110 <= len(data):
        magic = data[pos : pos + 6]
        if magic not in (b"070701", b"070702"):
            raise AssertionError(f"Invalid cpio magic at {pos}: {magic!r}")
        hdr = data[pos : pos + 110].decode("ascii")
        fields = [int(hdr[6 + i * 8 : 6 + (i + 1) * 8], 16) for i in range(13)]
        uid, gid, nlink, mtime, filesize, namesize = fields[2], fields[3], fields[4], fields[5], fields[6], fields[11]
        name_start = pos + 110
        name_raw = data[name_start : name_start + namesize]
        name = name_raw.rstrip(b"\x00").decode("utf-8", "replace")
        pos = ((name_start + namesize + 3) // 4) * 4
        if name == "TRAILER!!!":
            break
        entries.append({"name": name, "uid": uid, "gid": gid, "mtime": mtime, "filesize": filesize, "nlink": nlink})
        pos = ((pos + filesize + 3) // 4) * 4
    return entries


class UsbTestImageTests(unittest.TestCase):
    """VIOLET_TEST_USB_PROMPTS lets a computer answer the phone's own questions: never by
    default and never in a release (targets/moto-g-play-2024/usb_rules.rs)."""

    BOARD = REPO_ROOT / "targets/moto-g-play-2024"

    def defines(self, **environ):
        spec = importlib.util.spec_from_file_location("violet_fogona_build_usb", self.BOARD / "build.py")
        build = importlib.util.module_from_spec(spec)
        spec.loader.exec_module(build)
        said = io.StringIO()
        with contextlib.redirect_stdout(said):
            return build.usb_test_options(environ), said.getvalue()

    def test_only_a_build_that_asks_for_it_has_it_and_a_release_cannot(self) -> None:
        for environ in ({}, {"VIOLET_TEST_USB_PROMPTS": ""}, {"VIOLET_TEST_USB_PROMPTS": "0"},
                        {"VIOLET_RELEASE": "1"}, {"VIOLET_RELEASE": "1", "VIOLET_TEST_USB_PROMPTS": "0"}):
            self.assertEqual(self.defines(**environ), ([], ""), environ)
        defines, said = self.defines(VIOLET_TEST_USB_PROMPTS="1")
        self.assertEqual(defines, ["usb_test_prompts"])
        self.assertIn("TEST IMAGE", said)
        with self.assertRaisesRegex(SystemExit, "release"):
            self.defines(VIOLET_TEST_USB_PROMPTS="1", VIOLET_RELEASE="1")
        for other in ("yes", "true", "2", " 1"):
            with self.assertRaises(SystemExit):
                self.defines(VIOLET_TEST_USB_PROMPTS=other)

    def test_no_release_can_fail_a_draw_or_hold_the_power_key(self) -> None:
        source = REPO_ROOT / "image/packages/build.py"
        spec = importlib.util.spec_from_file_location("violet_package_build_usb", source)
        build = importlib.util.module_from_spec(spec)
        with mock.patch.object(sys, "path", [str(source.parent), str(REPO_ROOT / "tools"), *sys.path]):
            spec.loader.exec_module(build)
        ask = {"VIOLET_TEST_USB_PROMPTS": "1"}
        self.assertTrue(build.usb_test_image("fogona", ask))
        self.assertTrue(build.usb_test_image("fogona", {**ask, "VIOLET_RELEASE": "0"}))
        for target, environ in (("fogona", {}), ("fogona", {"VIOLET_TEST_USB_PROMPTS": "0"}), ("moto", ask), ("qemu", ask),
                                ("fogona", {**ask, "VIOLET_RELEASE": "1"})):
            self.assertFalse(build.usb_test_image(target, environ), (target, environ))
        # and nothing but that turns the two on
        lines = [line for line in source.read_text().splitlines() if '"cable_key"' in line or '"gpu_fault_test"' in line]
        self.assertEqual(len(lines), 2)
        self.assertTrue(all("if usb_test and" in line for line in lines))
        # each use of the module is behind the flag
        for name in ("gpu.rs", "gpu_mesh.rs", "gpu_recover.rs"):
            code = (self.BOARD / name).read_text().splitlines()
            for n, line in enumerate(code):
                if "inject" in line or "gpu_fault::" in line or "fault_word" in line:
                    self.assertIn("gpu_fault_test", "".join(code[max(0, n - 3):n + 1]), f"{name}:{n + 1}")

    def test_a_frame_of_a_page_is_found_in_a_component(self) -> None:
        source = REPO_ROOT / "image/packages/build.py"
        spec = importlib.util.spec_from_file_location("violet_package_build_frames", source)
        build = importlib.util.module_from_spec(spec)
        with mock.patch.object(sys, "path", [str(source.parent), str(REPO_ROOT / "tools"), *sys.path]):
            spec.loader.exec_module(build)
            import violet_arch
            # sub sp, sp, #0x380; sub sp, sp, #1, lsl #12; sub x0, x0, #1, lsl #12
            code = struct.pack("<3I", 0xD10E03FF, 0xD14007FF, 0xD1400400)
            text, data = (0, 1, 6, 0x100000, 0, len(code)), (0, 1, 2, 0x110000, 0, len(code))
            with mock.patch.object(violet_arch, "sections", return_value=([text, data], 0)):
                self.assertEqual(build.page_frames(code), [(0x100004, 4096)])

    def test_a_release_has_vulkan_with_its_own_key_and_no_gpu_diagnostic(self) -> None:
        spec = importlib.util.spec_from_file_location("violet_fogona_build_vulkan", self.BOARD / "build.py")
        board = importlib.util.module_from_spec(spec)
        spec.loader.exec_module(board)
        packages = board.packages_build()
        env = {"VIOLET_RELEASE": "1"}
        board.release_defaults(env)
        self.assertEqual((env["VIOLET_TURNIP_PLAY"], env["VIOLET_GPU_GOVERNOR"]), ("1", "auto"))
        packages.refuse_diagnostics(env)
        off = {"VIOLET_RELEASE": "1", "VIOLET_TURNIP_PLAY": "0"}
        board.release_defaults(off)
        self.assertNotIn("VIOLET_GPU_GOVERNOR", off)
        for flavour in ("0", ""):
            dev = {"VIOLET_RELEASE": flavour}
            board.release_defaults(dev)
            self.assertEqual(dev, {"VIOLET_RELEASE": flavour})
        for name in packages.GPU_DIAGNOSTICS:
            packages.refuse_diagnostics({"VIOLET_RELEASE": "0", name: "1"})
            with self.assertRaises(SystemExit, msg=name):
                packages.refuse_diagnostics({**env, name: "1"})
            with mock.patch.dict(os.environ, {**env, name: "1"}), self.assertRaises(SystemExit, msg=name):
                board.build(Path("/unused"), gpu_firmware=Path("/unused"))
        with self.assertRaises(SystemExit):
            packages.refuse_diagnostics({**env, "VIOLET_GPU_GOVERNOR": "2"})
        with tempfile.TemporaryDirectory() as tmp:
            repo, dest = Path(tmp) / "repo", Path(tmp)
            pinned = packages.shader_key(REPO_ROOT, dest, env).read_text()
            point = ota_bundle.sign.public_point(REPO_ROOT / "image/keys/vulkan-games.pub.pem")
            self.assertIn(",".join(map(str, point)), pinned)
            self.assertEqual(packages.GAMES_MARK, ota_bundle.GAMES_MARK)
            with self.assertRaises(SystemExit):  # no committed key: no image, never the machine's own
                packages.shader_key(repo, dest, env)
            with self.assertRaises(SystemExit):
                packages.shader_key(REPO_ROOT, dest, {})

    def test_nothing_else_can_turn_it_on(self) -> None:
        tracked = subprocess.run(["git", "-C", str(REPO_ROOT), "grep", "-l", "--untracked", "usb_test_prompts"],
                                 capture_output=True, text=True, check=True).stdout.split()
        # (check_aarch64.py compiles such a supervisor, for no image.)
        self.assertEqual(sorted(set(tracked) - {"tools/test_release_invariants.py", "services/check_aarch64.py"}),
                         ["targets/moto-g-play-2024/build.py", "targets/moto-g-play-2024/usb_rules.rs"])
        with tempfile.TemporaryDirectory() as tmp:
            source = Path(tmp) / "image.rs"
            source.write_text(f'#[allow(dead_code, unused_imports)] #[path = "{self.BOARD}/usb_rules.rs"] mod rules;\n'
                              "fn main() { let mut out = [0; 4096]; let mut text = rules::Text::new(&mut out); "
                              "rules::Health::default().write(&mut text); let n = text.len(); "
                              'print!("{} {}", rules::TEST_IMAGE, std::str::from_utf8(&out[..n]).unwrap()); }\n')
            for flags, want in ([], "false"), (["--cfg=usb_test_prompts"], "true"):
                subprocess.run([rut.resolve_rustc(), "--edition=2021", "-O", *flags, source, "-o", f"{tmp}/image"], check=True)
                said = subprocess.run([f"{tmp}/image"], capture_output=True).stdout
                self.assertTrue(said.startswith(want.encode()) and (ota_bundle.TEST_MARK in said) == (want == "true"))
                self.assertEqual(ota_bundle.TEST_MARK in Path(f"{tmp}/image").read_bytes(), want == "true")

    def test_the_release_key_signs_no_test_image(self) -> None:
        note = ota_bundle.VERSION_NOTE + struct.pack("<2I", 3, 3 ^ 0xFFFFFFFF)
        with tempfile.TemporaryDirectory() as tmp:
            key = ota_bundle.sign.developer_key(Path(tmp))
            point = ota_bundle.sign.public_point(key)
            plain = b"Z" * 64 + note + ota_bundle.RELEASE_MARK + point
            marked = plain + ota_bundle.TEST_MARK + b"\n"

            def signer(key_id):
                return ota_bundle.sign.Signer("qemu", key_id, {key_id: point}, private=key)
            for key_id, image in ((1, plain), (2, plain), (2, marked)):
                data = ota_bundle.bundle(signer(key_id), 3, ota_bundle.LAYOUT_QEMU, image)
                self.assertEqual(ota_bundle.verify(data, {key_id: point}, "qemu"), 3)
            with self.assertRaisesRegex(ValueError, "test image"):
                ota_bundle.bundle(signer(1), 3, ota_bundle.LAYOUT_QEMU, marked)
            # the command a release is signed with: it says so and leaves nothing behind
            for name in ota_bundle.QEMU_FILES:
                (Path(tmp) / name).write_bytes(marked)
            out = Path(tmp) / "release.vota"
            with mock.patch.object(ota_bundle.sign, "config", return_value=signer(1)), \
                    self.assertRaisesRegex(SystemExit, "test image"):
                ota_bundle.main(["qemu", "--image", tmp, "-o", str(out)])
            self.assertFalse(out.exists())

            # and publishing looks for itself, whoever signed
            (Path(tmp) / "boot.img").write_bytes(marked)
            (Path(tmp) / "package-keys.json").write_text("{}")
            for channel in ("rc", "prod"):
                with mock.patch.object(publish_ota.subprocess, "run") as run, self.assertRaisesRegex(SystemExit, "test image"):
                    publish_ota.main(["--channel", channel, "--build", tmp, "--version", "3"])
                run.assert_not_called()


class ReleaseBuildGuardrailsTests(unittest.TestCase):
    """Release-only guardrails across real build entry points: refuse --audio-bench,
    --timeout-sec, private test env vars, and accidental local development
    companion keys in VIOLET_RELEASE=1 while preserving normal developer builds."""

    FOGONA_BUILD = REPO_ROOT / "targets/moto-g-play-2024/build.py"
    MOTO64_BUILD = REPO_ROOT / "targets/moto-g-pure/build64.py"
    QEMU64_BUILD = REPO_ROOT / "targets/qemu64/stack.py"
    PACKAGES_BUILD = REPO_ROOT / "image/packages/build.py"

    @staticmethod
    def _load(name: str, path: Path):
        spec = importlib.util.spec_from_file_location(name, path)
        mod = importlib.util.module_from_spec(spec)
        spec.loader.exec_module(mod)
        return mod

    @staticmethod
    def _make_disposable_p256(directory: Path, stem: str = "companion") -> tuple[Path, Path]:
        priv = directory / f"{stem}.pem"
        pub = directory / f"{stem}.pub.pem"
        subprocess.run(
            ["openssl", "ecparam", "-name", "prime256v1", "-genkey", "-noout", "-out", str(priv)],
            check=True,
            capture_output=True,
        )
        subprocess.run(
            ["openssl", "ec", "-in", str(priv), "-pubout", "-out", str(pub)],
            check=True,
            capture_output=True,
        )
        return priv, pub

    def test_release_refuses_audio_bench_and_timeout_sec_while_dev_keeps_them(self) -> None:
        board = self._load("violet_fogona_guardrails", self.FOGONA_BUILD)
        with tempfile.TemporaryDirectory() as tmp:
            _, pub = self._make_disposable_p256(Path(tmp))
            rel_env = {"VIOLET_RELEASE": "1", "VIOLET_SHIELD_KEY": str(pub), "VIOLET_SYSTEM_VERSION": "22"}

            # Positive release check: clean release options + explicit VIOLET_SYSTEM_VERSION pass guardrails.
            board.refuse_release_options(rel_env, timeout_sec=0, audio_bench=False)
            self.assertEqual(board.require_release_system_version(rel_env), 22)
            sentinel = RuntimeError("reached-downstream-board-setup")
            with mock.patch.dict(os.environ, {**rel_env, "VIOLET_TURNIP_PLAY": "1", "VIOLET_GPU_GOVERNOR": "auto"}, clear=False), \
                    mock.patch.object(board, "require_touch", side_effect=sentinel):
                with self.assertRaisesRegex(RuntimeError, "reached-downstream-board-setup"):
                    board.build(Path(tmp) / "out", gpu_firmware=Path(tmp) / "gpu", wlan_firmware=Path(tmp) / "wlan")

            # Negative release check: Fogona release requires explicit valid VIOLET_SYSTEM_VERSION.
            for bad_ver in ("", "0", "abc", "-1", "1000000000"):
                bad_env = {"VIOLET_RELEASE": "1", "VIOLET_SHIELD_KEY": str(pub)}
                if bad_ver:
                    bad_env["VIOLET_SYSTEM_VERSION"] = bad_ver
                with self.assertRaisesRegex(SystemExit, "VIOLET_SYSTEM_VERSION", msg=bad_ver):
                    board.require_release_system_version(bad_env)
                with mock.patch.dict(os.environ, bad_env, clear=True):
                    with self.assertRaisesRegex(SystemExit, "VIOLET_SYSTEM_VERSION", msg=bad_ver):
                        board.build(Path(tmp) / "out", gpu_firmware=Path(tmp) / "gpu")

            # Positive developer parity check: VIOLET_RELEASE=0 with VIOLET_SYSTEM_VERSION=21 and VIOLET_RELEASE_PARITY=1 passes.
            parity_env = {"VIOLET_RELEASE": "0", "VIOLET_SYSTEM_VERSION": "21", "VIOLET_RELEASE_PARITY": "1"}
            self.assertIsNone(board.require_release_system_version(parity_env))
            with mock.patch.dict(os.environ, parity_env, clear=True), \
                    mock.patch.object(board, "require_touch", side_effect=sentinel):
                with self.assertRaisesRegex(RuntimeError, "reached-downstream-board-setup"):
                    board.build(Path(tmp) / "out", timeout_sec=0)

            # Negative release checks: board.refuse_release_options, board.build, board.build_kernel, and real CLI.
            for kwargs, needle in (
                ({"audio_bench": True}, "--audio-bench"),
                ({"timeout_sec": 180}, "--timeout-sec"),
                ({"timeout_sec": -5}, "--timeout-sec"),
            ):
                with self.assertRaisesRegex(SystemExit, needle, msg=kwargs):
                    board.refuse_release_options(rel_env, **kwargs)
                with mock.patch.dict(os.environ, {**rel_env, "VIOLET_TURNIP_PLAY": "0"}, clear=False):
                    with self.assertRaisesRegex(SystemExit, needle, msg=kwargs):
                        board.build(Path(tmp) / "out", **kwargs)

            with mock.patch.dict(os.environ, rel_env, clear=False):
                with self.assertRaisesRegex(SystemExit, "--timeout-sec"):
                    board.build_kernel(Path(tmp) / "out", timeout_sec=60)

            clean_env = {k: v for k, v in os.environ.items() if not k.startswith("VIOLET_")}
            clean_env.update(rel_env)
            for cli_args, extra_env, needle in (
                (["--audio-bench"], {}, "--audio-bench"),
                (["--timeout-sec", "180"], {}, "--timeout-sec"),
            ):
                res = subprocess.run(
                    [sys.executable, str(self.FOGONA_BUILD), *cli_args],
                    cwd=REPO_ROOT,
                    env={**clean_env, **extra_env},
                    capture_output=True,
                    text=True,
                )
                self.assertNotEqual(res.returncode, 0, cli_args)
                self.assertIn(needle, res.stderr, cli_args)

            # Positive developer checks: VIOLET_RELEASE=0 and unset keep --audio-bench and --timeout-sec.
            for dev_env in ({"VIOLET_RELEASE": "0"}, {}):
                board.refuse_release_options(dev_env, timeout_sec=180, audio_bench=True)
            with mock.patch.dict(os.environ, {"VIOLET_RELEASE": "0"}, clear=False), \
                    mock.patch.object(board, "require_touch", side_effect=sentinel):
                with self.assertRaisesRegex(RuntimeError, "reached-downstream-board-setup"):
                    board.build(Path(tmp) / "out", timeout_sec=180, audio_bench=True)

    def test_release_refuses_local_dev_companion_key_and_accepts_explicit_key(self) -> None:
        packages = self._load("violet_packages_guardrails", self.PACKAGES_BUILD)
        moto64 = self._load("violet_moto64_guardrails", self.MOTO64_BUILD)
        qemu64 = self._load("violet_qemu64_guardrails", self.QEMU64_BUILD)

        with tempfile.TemporaryDirectory() as tmp:
            root = Path(tmp)
            fake_repo = root / "repo"
            fake_repo.mkdir()
            dest = root / "dest"
            dest.mkdir()
            ext_keys = root / "ext-keys"
            ext_keys.mkdir()
            _, rel_pub = self._make_disposable_p256(ext_keys, "release-companion")

            # Negative release 1: unset VIOLET_SHIELD_KEY never creates or uses build/shield/companion-signing.pem.
            with self.assertRaisesRegex(SystemExit, "VIOLET_SHIELD_KEY"):
                packages.companion_key(fake_repo, dest, {"VIOLET_RELEASE": "1"})
            self.assertFalse((fake_repo / "build/shield/companion-signing.pem").exists())

            # Negative release 2: missing VIOLET_SHIELD_KEY path fails closed without generating a file.
            missing = ext_keys / "missing.pub.pem"
            with self.assertRaisesRegex(SystemExit, "not found"):
                packages.companion_key(fake_repo, dest, {"VIOLET_RELEASE": "1", "VIOLET_SHIELD_KEY": str(missing)})
            self.assertFalse(missing.exists())

            # Positive developer 1: unset VIOLET_SHIELD_KEY generates build/shield/companion-signing.pem and pins it.
            dev_rs = packages.companion_key(fake_repo, dest, {"VIOLET_RELEASE": "0"})
            dev_pem = fake_repo / "build/shield/companion-signing.pem"
            self.assertTrue(dev_pem.is_file())
            self.assertEqual(stat.S_IMODE(dev_pem.stat().st_mode), 0o600)
            dev_point = qsign.public_point(dev_pem)
            self.assertIn(",".join(map(str, dev_point)), dev_rs.read_text())

            # Negative release 3: even when build/shield/companion-signing.pem already exists, unset VIOLET_SHIELD_KEY fails.
            with self.assertRaisesRegex(SystemExit, "VIOLET_SHIELD_KEY"):
                packages.companion_key(fake_repo, dest, {"VIOLET_RELEASE": "1"})

            # Negative release 4: pointing VIOLET_SHIELD_KEY at build/shield/companion-signing.pem (directly or via symlink) fails.
            symlink_to_dev = ext_keys / "link-to-dev.pem"
            symlink_to_dev.symlink_to(dev_pem)
            for bad_path in (dev_pem, symlink_to_dev):
                with self.assertRaisesRegex(SystemExit, "local development companion key", msg=bad_path):
                    packages.companion_key(fake_repo, dest, {"VIOLET_RELEASE": "1", "VIOLET_SHIELD_KEY": str(bad_path)})

            # Negative release 5: VIOLET_DEV_KEY_SEED is refused in release even with a valid VIOLET_SHIELD_KEY.
            for seed in ("shared-seed", "0"):
                env = {"VIOLET_RELEASE": "1", "VIOLET_SHIELD_KEY": str(rel_pub), "VIOLET_DEV_KEY_SEED": seed}
                with self.assertRaisesRegex(SystemExit, "VIOLET_DEV_KEY_SEED", msg=seed):
                    packages.refuse_diagnostics(env)
                with self.assertRaisesRegex(SystemExit, "VIOLET_DEV_KEY_SEED", msg=seed):
                    packages.companion_key(fake_repo, dest, env)

            # Positive release: explicit existing public PEM outside build/shield is pinned cleanly.
            rel_dest = root / "rel-dest"
            rel_dest.mkdir()
            rel_rs = packages.companion_key(fake_repo, rel_dest, {"VIOLET_RELEASE": "1", "VIOLET_SHIELD_KEY": str(rel_pub)})
            rel_point = qsign.public_point(rel_pub)
            self.assertIn(",".join(map(str, rel_point)), rel_rs.read_text())
            self.assertNotEqual(rel_point, dev_point)

            # Positive developer 2: deterministic VIOLET_DEV_KEY_SEED still works for developer builds.
            repo_a, repo_b = root / "dev-a", root / "dev-b"
            dest_a, dest_b = root / "dest-a", root / "dest-b"
            for d in (repo_a, repo_b, dest_a, dest_b):
                d.mkdir()
            rs_a = packages.companion_key(repo_a, dest_a, {"VIOLET_RELEASE": "0", "VIOLET_DEV_KEY_SEED": "dev-seed-1"})
            rs_b = packages.companion_key(repo_b, dest_b, {"VIOLET_DEV_KEY_SEED": "dev-seed-1"})
            self.assertEqual(rs_a.read_text(), rs_b.read_text())

            # Real build entry points fail closed when VIOLET_RELEASE=1 has no VIOLET_SHIELD_KEY.
            clean_env = {k: v for k, v in os.environ.items() if not k.startswith("VIOLET_")}
            clean_env["VIOLET_RELEASE"] = "1"
            res = subprocess.run(
                [sys.executable, str(self.FOGONA_BUILD)],
                cwd=REPO_ROOT,
                env=clean_env,
                capture_output=True,
                text=True,
            )
            self.assertNotEqual(res.returncode, 0)
            self.assertIn("VIOLET_SHIELD_KEY", res.stderr)

            with mock.patch.dict(os.environ, clean_env, clear=True):
                with self.assertRaisesRegex(SystemExit, "VIOLET_SHIELD_KEY"):
                    moto64.build(root / "moto-out", root / "unused-stock.img")
                with self.assertRaisesRegex(SystemExit, "VIOLET_SHIELD_KEY"):
                    qemu64.build(root / "qemu-out")
                with self.assertRaisesRegex(SystemExit, "VIOLET_SHIELD_KEY"):
                    packages.components(fake_repo, root / "pkg-out", "clang", [], "rustc")

    def test_release_refuses_other_dev_only_env_flags_while_dev_keeps_them(self) -> None:
        packages = self._load("violet_packages_env_guardrails", self.PACKAGES_BUILD)
        for name in ("VIOLET_SENTINEL_FAULT", "VIOLET_LOOP_METER", "VIOLET_MOTION_SLOW"):
            packages.refuse_diagnostics({"VIOLET_RELEASE": "0", name: "1"})
            packages.refuse_diagnostics({name: "1"})
            packages.refuse_diagnostics({"VIOLET_RELEASE": "1", name: "0"})
            with self.assertRaisesRegex(SystemExit, name, msg=name):
                packages.refuse_diagnostics({"VIOLET_RELEASE": "1", name: "1"})

    def test_phone_hardware_defaults(self):
        board = self._load("fogona_defaults", self.FOGONA_BUILD)
        with tempfile.TemporaryDirectory() as tmp:
            root = Path(tmp)
            raw = root / "radio-assets/radio.raw"
            raw.parent.mkdir()
            ipa = root / "ipa-firmware.tar"
            def options(**overrides):
                return argparse.Namespace(out=root, no_radio=False, no_gpu=False,
                                          fp_radio_raw=None, ipa_firmware=None, **overrides)
            with mock.patch.object(board, "gpu_cache_roots", return_value=[root / "empty", root]):
                self.assertFalse(board.phone_hardware(options(lightweight=True), {}))
                with self.assertRaisesRegex(SystemExit, "development only"):
                    board.phone_hardware(options(lightweight=True), {"VIOLET_RELEASE": "1"})
                for path in (raw, ipa):
                    with self.assertRaisesRegex(SystemExit, path.name):
                        board.phone_hardware(options(lightweight=False), {})
                    path.write_bytes(b"input")
                for env in ({}, {"VIOLET_RELEASE": "1"}):
                    args = options(lightweight=False)
                    self.assertTrue(board.phone_hardware(args, env))
                    self.assertTrue(args.fp_service and args.require_gpu)
                    self.assertEqual((args.fp_radio_raw, args.ipa_firmware), (raw, ipa))
                    self.assertEqual(env["VIOLET_TURNIP_PLAY"], "1")
                    self.assertEqual(env["VIOLET_GPU_GOVERNOR"], "auto")

    def test_release_refuses_omitted_gpu_radio_or_app_inputs_while_dev_keeps_them(self) -> None:
        board = self._load("violet_fogona_incomplete_guardrails", self.FOGONA_BUILD)
        with tempfile.TemporaryDirectory() as tmp:
            root = Path(tmp)
            _, pub = self._make_disposable_p256(root)
            rel_env = {"VIOLET_RELEASE": "1", "VIOLET_SHIELD_KEY": str(pub), "VIOLET_SYSTEM_VERSION": "22"}
            gpu_dir = root / "gpu"
            wlan_tar = root / "wlan.tar"
            sentinel = RuntimeError("reached-downstream-board-setup")

            # Positive release checks: valid complete release profiles (both default Vulkan and VIOLET_TURNIP_PLAY=0).
            board.refuse_release_options(
                rel_env, timeout_sec=0, audio_bench=False,
                skip_initfs=False, no_radio=False, no_gpu=False,
            )
            for extra_env in (
                {"VIOLET_TURNIP_PLAY": "1", "VIOLET_GPU_GOVERNOR": "auto"},
                {"VIOLET_TURNIP_PLAY": "0"},
            ):
                with mock.patch.dict(os.environ, {**rel_env, **extra_env}, clear=False), \
                        mock.patch.object(board, "require_touch", side_effect=sentinel):
                    with self.assertRaisesRegex(RuntimeError, "reached-downstream-board-setup", msg=extra_env):
                        board.build(root / "out", gpu_firmware=gpu_dir, wlan_firmware=wlan_tar)

            # Negative release checks on refuse_release_options(): bring-up flags & app-stripping env vars.
            for kwargs, extra_env, needle in (
                ({"skip_initfs": True}, {}, "--skip-initfs"),
                ({"no_radio": True}, {}, "--no-radio"),
                ({"no_gpu": True}, {}, "--no-gpu"),
                ({}, {"VIOLET_OPEN_SKIP": "home,settings"}, "VIOLET_OPEN_SKIP"),
                ({}, {"VIOLET_OPEN_NO_PYTHON": "1"}, "VIOLET_OPEN_NO_PYTHON"),
            ):
                with self.assertRaisesRegex(SystemExit, needle, msg=(kwargs, extra_env)):
                    board.refuse_release_options({**rel_env, **extra_env}, **kwargs)

            # Negative release checks on board.build() even when VIOLET_TURNIP_PLAY=0.
            for build_kwargs, extra_env, needle in (
                ({"skip_initfs": True, "gpu_firmware": gpu_dir, "wlan_firmware": wlan_tar}, {"VIOLET_TURNIP_PLAY": "0"}, "--skip-initfs"),
                ({"gpu_firmware": None, "wlan_firmware": wlan_tar}, {"VIOLET_TURNIP_PLAY": "0"}, "--gpu-firmware"),
                ({"gpu_firmware": gpu_dir, "wlan_firmware": None}, {"VIOLET_TURNIP_PLAY": "0"}, "--wlan-firmware"),
                ({"gpu_firmware": gpu_dir, "wlan_firmware": wlan_tar}, {"VIOLET_TURNIP_PLAY": "0", "VIOLET_OPEN_SKIP": "home"}, "VIOLET_OPEN_SKIP"),
                ({"gpu_firmware": gpu_dir, "wlan_firmware": wlan_tar}, {"VIOLET_TURNIP_PLAY": "0", "VIOLET_OPEN_NO_PYTHON": "1"}, "VIOLET_OPEN_NO_PYTHON"),
            ):
                with mock.patch.dict(os.environ, {**rel_env, **extra_env}, clear=False):
                    with self.assertRaisesRegex(SystemExit, needle, msg=(build_kwargs, extra_env)):
                        board.build(root / "out", **build_kwargs)

            # Negative release checks via real Fogona CLI subprocess (including VIOLET_TURNIP_PLAY=0).
            clean_env = {k: v for k, v in os.environ.items() if not k.startswith("VIOLET_")}
            clean_env.update(rel_env)
            for cli_args, extra_env, needle in (
                (["--skip-initfs"], {"VIOLET_TURNIP_PLAY": "0"}, "--skip-initfs"),
                (["--no-radio"], {"VIOLET_TURNIP_PLAY": "0"}, "--no-radio"),
                (["--no-gpu"], {"VIOLET_TURNIP_PLAY": "0"}, "--no-gpu"),
                ([], {"VIOLET_TURNIP_PLAY": "0", "VIOLET_OPEN_SKIP": "home"}, "VIOLET_OPEN_SKIP"),
                ([], {"VIOLET_TURNIP_PLAY": "0", "VIOLET_OPEN_NO_PYTHON": "1"}, "VIOLET_OPEN_NO_PYTHON"),
            ):
                res = subprocess.run(
                    [sys.executable, str(self.FOGONA_BUILD), *cli_args],
                    cwd=REPO_ROOT,
                    env={**clean_env, **extra_env},
                    capture_output=True,
                    text=True,
                )
                self.assertNotEqual(res.returncode, 0, (cli_args, extra_env))
                self.assertIn(needle, res.stderr, (cli_args, extra_env))

            # Positive developer checks: VIOLET_RELEASE=0 and unset preserve --skip-initfs, --no-radio, --no-gpu,
            # omitted firmware, VIOLET_OPEN_SKIP, and VIOLET_OPEN_NO_PYTHON.
            for dev_env in (
                {"VIOLET_RELEASE": "0", "VIOLET_OPEN_SKIP": "ladybird", "VIOLET_OPEN_NO_PYTHON": "1"},
                {"VIOLET_OPEN_SKIP": "ladybird", "VIOLET_OPEN_NO_PYTHON": "1"},
            ):
                board.refuse_release_options(
                    dev_env, timeout_sec=60, audio_bench=True,
                    skip_initfs=True, no_radio=True, no_gpu=True,
                )
                with mock.patch.dict(os.environ, dev_env, clear=False), \
                        mock.patch.object(board, "require_touch", side_effect=sentinel):
                    with self.assertRaisesRegex(RuntimeError, "reached-downstream-board-setup", msg=dev_env):
                        board.build(root / "out", skip_initfs=True, gpu_firmware=None, wlan_firmware=None)


class ReproducibilityAndLeakTests(unittest.TestCase):
    def test_archive_c_reproducibility_across_builds(self) -> None:
        with tempfile.TemporaryDirectory() as td:
            root = Path(td)
            c_src = root / "mod.c"
            c_src.write_text("int violet_add(int a, int b) { return a + b; }\n", encoding="utf-8")
            cas = rut.CompileCAS(root / "cas")
            ar1 = root / "run1" / "libm.a"
            ar2 = root / "run2" / "libm.a"
            ok1, err1, hit1 = cas.archive_c("cc", [(c_src, ["-O2"])], ar1, cwd=root)
            self.assertTrue(ok1, err1)
            self.assertFalse(hit1)
            time.sleep(1.1)
            # Clear delivered dest and rebuild via fresh CAS disable vs fresh CAS dir to prove ar determinism
            cas2 = rut.CompileCAS(root / "cas2")
            ok2, err2, hit2 = cas2.archive_c("cc", [(c_src, ["-O2"])], ar2, cwd=root)
            self.assertTrue(ok2, err2)
            self.assertFalse(hit2)
            self.assertEqual(ar1.read_bytes(), ar2.read_bytes(), "ar rcs output non-deterministic across >1s builds")

            # Cross-checkout archive_c reuse via mocked REPO root hits CAS and produces identical archive bytes
            wt_a = root / "wt_a"
            wt_b = root / "wt_b"
            for wt in (wt_a, wt_b):
                wt.mkdir()
                (wt / "mod.c").write_text("int violet_add(int a, int b) { return a + b; }\n", encoding="utf-8")
            cas_cross = rut.CompileCAS(root / "cas_cross")
            cross1 = root / "cross1.a"
            cross2 = root / "cross2.a"
            with mock.patch.object(rut, "REPO", wt_a), mock.patch.object(rut, "REPO_REAL", wt_a.resolve()):
                ok_c1, err_c1, hit_c1 = cas_cross.archive_c("cc", [(wt_a / "mod.c", ["-O2"])], cross1, cwd=wt_a)
            with mock.patch.object(rut, "REPO", wt_b), mock.patch.object(rut, "REPO_REAL", wt_b.resolve()):
                ok_c2, err_c2, hit_c2 = cas_cross.archive_c("cc", [(wt_b / "mod.c", ["-O2"])], cross2, cwd=wt_b)
            self.assertTrue(ok_c1 and ok_c2, err_c1 + err_c2)
            self.assertFalse(hit_c1)
            self.assertTrue(hit_c2, "Cross-worktree archive_c should hit CAS")
            self.assertEqual(cross1.read_bytes(), cross2.read_bytes())

    def test_built_guest_images_zero_user_leaks_and_deterministic_cpio_if_present(self) -> None:
        qemu_dir = REPO_ROOT / "build" / "sel4" / "qemu-aarch64"
        qbin = qemu_dir / "qemu64.bin"
        initfs = qemu_dir / "initfs.cpio"
        if not AUDIT_BUILT_IMAGES:
            self.skipTest("scans the built image only with --audit-artifacts")
        if not (qbin.is_file() and initfs.is_file()):
            self.skipTest("build/sel4/qemu-aarch64 not present")
        bin_leaks = scan_user_paths(qbin)
        self.assertEqual(bin_leaks, [], f"POSIX /Users/ leaks found in qemu64.bin: {bin_leaks}")
        cpio_leaks = scan_user_paths(initfs)
        self.assertEqual(cpio_leaks, [], f"POSIX /Users/ leaks found in initfs.cpio: {cpio_leaks}")
        entries = _read_cpio_newc_entries(initfs)
        self.assertGreater(len(entries), 10)
        non_zero = [e for e in entries if e["uid"] != 0 or e["gid"] != 0 or e["mtime"] != 0]
        self.assertEqual(non_zero, [], f"Non-deterministic uid/gid/mtime in initfs.cpio: {non_zero[:5]}")

    def test_rustc_remap_strips_user_paths(self) -> None:
        rustc_bin = rut.resolve_rustc()
        with tempfile.TemporaryDirectory() as td:
            fake_repo = Path(td) / "Users" / "fakedev" / "VioletOS"
            fake_repo.mkdir(parents=True)
            src = fake_repo / "main.rs"
            src.write_text('fn main() { if std::env::args().len() > 99 { panic!("at {}:{}", file!(), line!()); } }\n', encoding="utf-8")
            cas = rut.CompileCAS(Path(td) / "cas")
            out_bin = Path(td) / "bin" / "remapped"
            with mock.patch.object(rut, "REPO", fake_repo), mock.patch.object(rut, "REPO_REAL", fake_repo.resolve()):
                ok, err, _hit = cas.compile_rustc(rustc_bin, ["--edition=2021", "-O", str(src)], out_bin, cwd=fake_repo)
                self.assertTrue(ok, err)
                leaks = scan_user_paths(out_bin)
                self.assertNotIn("fakedev", leaks, f"Unremapped REPO /Users/fakedev leaked into rustc binary: {leaks}")
                stripped_bin = Path(td) / "bin" / "remapped_stripped"
                ok_s, err_s, _ = cas.compile_rustc(
                    rustc_bin, ["--edition=2021", "-O", "-Cstrip=symbols", str(src)], stripped_bin, cwd=fake_repo
                )
                self.assertTrue(ok_s, err_s)
                self.assertEqual(scan_user_paths(stripped_bin), [])


class CacheSoundnessTests(unittest.TestCase):
    def test_compile_cas_invalidation_and_cross_checkout_hits(self) -> None:
        rustc_bin = rut.resolve_rustc()
        with tempfile.TemporaryDirectory() as td:
            root = Path(td)
            cas_dir = root / "shared-cas"
            cas = rut.CompileCAS(cas_dir)

            # Worktree A vs Worktree B with identical relative source tree under REPO_ROOT
            wt_a = root / "wt_alpha"
            wt_b = root / "wt_beta"
            for wt in (wt_a, wt_b):
                wt.mkdir()
                (wt / "hdr.h").write_text("#define VAL 11\n", encoding="utf-8")
                (wt / "prog.c").write_text('#include "hdr.h"\nint main(void){return VAL;}\n', encoding="utf-8")

            exe_a = root / "out_a" / "prog"
            with mock.patch.object(rut, "REPO", wt_a), mock.patch.object(rut, "REPO_REAL", wt_a.resolve()):
                ok, err, hit = cas.compile_cc("cc", ["-O2", "prog.c"], exe_a, cwd=wt_a)
            self.assertTrue(ok, err)
            self.assertFalse(hit)
            self.assertEqual(subprocess.run([str(exe_a)], capture_output=True).returncode, 11)

            # Different worktree path, identical relative layout & content -> CAS HIT
            exe_b = root / "out_b" / "prog"
            with mock.patch.object(rut, "REPO", wt_b), mock.patch.object(rut, "REPO_REAL", wt_b.resolve()):
                ok, err, hit = cas.compile_cc("cc", ["-O2", "prog.c"], exe_b, cwd=wt_b)
                self.assertTrue(ok, err)
                self.assertTrue(hit, "Cross-worktree identical relative C build should hit CAS")

                # Transitive header edit invalidates
                (wt_b / "hdr.h").write_text("#define VAL 22\n", encoding="utf-8")
                ok, err, hit = cas.compile_cc("cc", ["-O2", "prog.c"], exe_b, cwd=wt_b)
                self.assertTrue(ok, err)
                self.assertFalse(hit, "Transitive header edit failed to invalidate compile_cc CAS")
                self.assertEqual(subprocess.run([str(exe_b)], capture_output=True).returncode, 22)

                # Compiler flag change invalidates
                ok, err, hit = cas.compile_cc("cc", ["-O0", "prog.c"], exe_b, cwd=wt_b)
                self.assertTrue(ok, err)
                self.assertFalse(hit)

                # Env toggle (SDKROOT / CPATH) invalidates compile_cc
                saved_cpath = os.environ.get("CPATH")
                try:
                    inc_extra = root / "extra_inc"
                    inc_extra.mkdir()
                    os.environ["CPATH"] = str(inc_extra)
                    ok, err, hit = cas.compile_cc("cc", ["-O2", "prog.c"], exe_b, cwd=wt_b)
                    self.assertTrue(ok, err)
                    self.assertFalse(hit, "CPATH env change failed to invalidate compile_cc CAS")
                finally:
                    if saved_cpath is None:
                        os.environ.pop("CPATH", None)
                    else:
                        os.environ["CPATH"] = saved_cpath

            # Rustc `-C link-arg=<obj>` edit invalidates rustc CAS
            link_c = wt_a / "extra_link.c"
            link_c.write_text("int violet_extra_sym(void) { return 7; }\n", encoding="utf-8")
            link_obj = wt_a / "extra_link.o"
            subprocess.run(["/usr/bin/cc", "-c", str(link_c), "-o", str(link_obj)], check=True)
            rs_src = wt_a / "main.rs"
            rs_src.write_text(
                'extern "C" { fn violet_extra_sym() -> i32; }\n'
                'fn main() { std::process::exit(unsafe { violet_extra_sym() }); }\n',
                encoding="utf-8",
            )
            rs_out = root / "rs_out" / "bin"
            ok, err, hit = cas.compile_rustc(
                rustc_bin, ["--edition=2021", "-C", f"link-arg={link_obj}", str(rs_src)], rs_out, cwd=wt_a
            )
            self.assertTrue(ok, err)
            self.assertFalse(hit)
            self.assertEqual(subprocess.run([str(rs_out)], capture_output=True).returncode, 7)

            # Rebuild -> hit
            ok, err, hit = cas.compile_rustc(
                rustc_bin, ["--edition=2021", "-C", f"link-arg={link_obj}", str(rs_src)], rs_out, cwd=wt_a
            )
            self.assertTrue(ok, err)
            self.assertTrue(hit)

            # Mutate linked .o -> MUST invalidate!
            link_c.write_text("int violet_extra_sym(void) { return 19; }\n", encoding="utf-8")
            subprocess.run(["/usr/bin/cc", "-c", str(link_c), "-o", str(link_obj)], check=True)
            ok, err, hit = cas.compile_rustc(
                rustc_bin, ["--edition=2021", "-C", f"link-arg={link_obj}", str(rs_src)], rs_out, cwd=wt_a
            )
            self.assertTrue(ok, err)
            self.assertFalse(hit, "Editing `-C link-arg=<path>` object failed to invalidate rustc CAS")
            self.assertEqual(subprocess.run([str(rs_out)], capture_output=True).returncode, 19)

    def test_violet_build_cas_prefix_remap_and_closure(self) -> None:
        with tempfile.TemporaryDirectory() as td:
            root = Path(td)
            repo = root / "repo"
            out = repo / "build" / "out"
            hdr = repo / "include" / "cfg.h"
            hdr.parent.mkdir(parents=True)
            out.mkdir(parents=True)
            gen = out / "gen.h"
            hdr.write_text("#define X 1\n", encoding="utf-8")
            gen.write_text("#define Y 2\n", encoding="utf-8")

            pairs = vbc.prefix_mappings(repo, out)
            aliases = [dst for _src, dst in pairs]
            self.assertEqual(aliases[0], "/violet", f"Shortest prefix (/violet) must precede /violet-out: {pairs}")
            self.assertIn("/violet-out", aliases)

            closure = vbc.encode_closure([hdr, gen], repo, out)
            self.assertIsNotNone(closure)
            self.assertTrue(vbc.verify_closure(closure, repo, out))
            # Mutate repo header -> closure must invalidate
            hdr.write_text("#define X 99\n", encoding="utf-8")
            self.assertFalse(vbc.verify_closure(closure, repo, out))

    def test_qemu_signing_and_boot_manifest_fail_closed(self) -> None:
        with self.assertRaises(SystemExit):
            qsign.config(REPO_ROOT, "qemu", environ={"VIOLET_RELEASE": "maybe"})
        with self.assertRaises(SystemExit):
            qsign.config(REPO_ROOT, "qemu", environ={"VIOLET_SIGNING_KEY": "/tmp/nonexistent.pem"})
        with self.assertRaises(SystemExit):
            qsign.config(REPO_ROOT, "qemu", environ={"VIOLET_RELEASE": "1"})

        with tempfile.TemporaryDirectory() as td:
            tmp = Path(td)
            pem = tmp / "test.pem"
            pem.write_text(qsign._seed_sec1_pem(b"violet-red-team-seed"), encoding="utf-8")
            pub = qsign.public_point(pem)
            with mock.patch.dict(os.environ, {"VIOLET_DISABLE_SIG_CACHE": "1"}):
                signer = qsign.Signer("qemu", qsign.RELEASE_KEY_ID, {qsign.RELEASE_KEY_ID: pub}, private=pem, release=True)
                # VPK2 sign + verify + tamper fail-closed
                img = b"\x00" * 16
                hdr = struct.pack("<4s5I", b"VPK2", 0x41365609, 9, 4096, len(img), __import__("binascii").crc32(img))
                vpk = signer.sign(hdr + img, 2)
                self.assertEqual(vpk, signer.sign(hdr + img, 2), "RFC-6979 P-256 VPK2 signature must be deterministic")
                self.assertEqual(qsign.verify(vpk, signer.keys, "qemu"), 2)
                bad_vpk = bytearray(vpk)
                bad_vpk[24] ^= 0x01
                with self.assertRaises(ValueError):
                    qsign.verify(bytes(bad_vpk), signer.keys, "qemu")

                # Release boot_manifest requires /apps binding + enforces rollback floor
                kern = b"KERNEL_BYTES"
                rt = b"ROOT_BYTES"
                apps = b"APPS_CPIO"
                with self.assertRaises(ValueError):
                    boot_manifest.build(signer, 2, kern, rt, apps=None)
                bm = boot_manifest.build(signer, 2, kern, rt, apps=apps)
                self.assertEqual(boot_manifest.verify(bm, signer.keys, "qemu", kern, rt, apps=apps, floor=2, require_apps=True).version, 2)
                with self.assertRaises(ValueError):
                    boot_manifest.verify(bm, signer.keys, "qemu", kern, rt, apps=apps, floor=3, require_apps=True)
                with self.assertRaises(ValueError):
                    boot_manifest.verify(bm, signer.keys, "qemu", kern, rt, apps=b"TAMPERED", floor=2, require_apps=True)
                # check_loader rejects missing verified marks or duplicate manifest
                loader_img = b"\x00" * 64 + boot_manifest.LOADER_MARKS[0] + boot_manifest.LOADER_MARKS[1] + bm
                boot_manifest.check_loader(loader_img, bm)
                with self.assertRaises(ValueError):
                    boot_manifest.check_loader(loader_img + bm, bm)

    def test_rustc_wrapper_canonicalizes_metadata_and_remaps(self) -> None:
        self.assertTrue(os.access(TOOLS_DIR / "rustc_wrapper.py", os.X_OK))
        probe = ["rustc", "--crate-name", "___", "--print=file-names"]
        self.assertEqual(rustc_wrapper.rewrite_args(probe, remaps=["--remap-path-prefix=/a=/b"], canonical_crates={"ak"}), probe)
        raw = [
            "rustc", "--crate-name", "ak", "--crate-type", "rlib", "--target", "aarch64-unknown-linux-musl",
            "-C", "metadata=abc123", "-C", "extra-filename=-abc123",
        ]
        got = rustc_wrapper.rewrite_args(raw, remaps=["--remap-path-prefix=/x=/violet"], canonical_crates={"ak"})
        self.assertIn("metadata=violet-ak-aarch64-unknown-linux-musl-rlib", got)
        self.assertIn("extra-filename=-abc123", got)
        self.assertEqual(got[-1], "--remap-path-prefix=/x=/violet")


def main(argv: list[str] | None = None) -> int:
    ap = argparse.ArgumentParser(description=__doc__, formatter_class=argparse.RawDescriptionHelpFormatter)
    ap.add_argument("--audit-artifacts", action="store_true", help="Also scan the built image under build/sel4/qemu-aarch64")
    ap.add_argument("-v", "--verbose", action="store_true")
    args = ap.parse_args(argv)
    global AUDIT_BUILT_IMAGES
    AUDIT_BUILT_IMAGES = args.audit_artifacts
    suite = unittest.defaultTestLoader.loadTestsFromModule(sys.modules[__name__])
    return 0 if unittest.TextTestRunner(verbosity=2 if args.verbose else 1).run(suite).wasSuccessful() else 1


if __name__ == "__main__":
    raise SystemExit(main())
