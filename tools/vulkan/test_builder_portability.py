"""Regression tests for Mac Vulkan builder path portability (no private siblings)."""
from __future__ import annotations

import importlib.util
import json
import os
from pathlib import Path
import shutil
import stat
import struct
import subprocess
import sys
import tempfile
import unittest
from unittest import mock

ROOT = Path(__file__).resolve().parents[2]
VULKAN_DIR = ROOT / "tools/vulkan"
sys.path.insert(0, str(VULKAN_DIR))
import repo_paths  # noqa: E402

sys.path.insert(0, str(ROOT / "tools"))
import elf_check  # noqa: E402


def _minimal_aarch64_static_pie() -> bytes:
    """Minimal AArch64 static PIE ELF accepted by tools/elf_check.py."""
    dynamic = struct.pack("<QQ", 0, 0)
    code_at = 0x10000
    data_at = 0x20000
    headers = [
        (1, 4, 0, 0, 0, 0x1000, 0x1000, 0x1000),
        (1, 5, 0x1000, code_at, code_at, 0x1000, 0x1000, 0x1000),
        (1, 6, 0x2000, data_at, data_at, 0x1000, 0x2000, 0x1000),
        (2, 6, 0x2000, data_at, data_at, len(dynamic), len(dynamic), 8),
        (elf_check.PT_GNU_RELRO, 4, 0x2000, data_at, data_at, 0x1000, 0x1000, 1),
    ]
    headers.insert(0, (elf_check.PT_PHDR, 4, 64, 64, 64, 56 * (len(headers) + 1), 56 * (len(headers) + 1), 8))
    ident = b"\x7fELF\x02\x01\x01" + bytes(9)
    head = ident + struct.pack("<HHIQQQIHHHHHH", 3, 183, 1, code_at, 64, 0, 0, 64, 56, len(headers), 64, 0, 0)
    image = bytearray(0x3000)
    blob = head + b"".join(struct.pack("<IIQQQQQQ", *h) for h in headers)
    image[:len(blob)] = blob
    image[0x2000:0x2000 + len(dynamic)] = dynamic
    image[0x0800:0x0800 + len(elf_check.SEAL_MARK)] = elf_check.SEAL_MARK
    return bytes(image)


def _write_executable(path: Path, content: str) -> None:
    path.parent.mkdir(parents=True, exist_ok=True)
    path.write_text(content)
    path.chmod(path.stat().st_mode | stat.S_IXUSR | stat.S_IXGRP | stat.S_IXOTH)


class BuilderPortabilityTests(unittest.TestCase):
    def test_no_private_vulkan_builder_references(self):
        forbidden = "VioletOS-" + "vulkan-builder"
        offenders = []
        for path in sorted(VULKAN_DIR.rglob("*")):
            if not path.is_file() or path.suffix not in (".py", ".sh"):
                continue
            if forbidden in path.read_text(errors="replace"):
                offenders.append(str(path.relative_to(ROOT)))
        self.assertEqual(offenders, [], f"Private sibling reference found in: {offenders}")

    def test_tools_dir_and_tool_script_preserve_explicit_override(self):
        with tempfile.TemporaryDirectory() as tmp:
            fake_root = Path(tmp) / "checkout"
            custom = Path(tmp) / "custom-tools"
            self.assertEqual(repo_paths.tools_dir(fake_root, env={}), fake_root.resolve() / "tools")
            self.assertEqual(repo_paths.tool_script("vbundle.py", fake_root, env={}),
                             fake_root.resolve() / "tools/vbundle.py")
            env = {"VIOLET_TOOLS_DIR": str(custom)}
            self.assertEqual(repo_paths.tools_dir(fake_root, env=env), custom)
            self.assertEqual(repo_paths.tool_script("vbundle.py", fake_root, env=env), custom / "vbundle.py")

    def test_musl_sysroot_resolution_and_overrides(self):
        with tempfile.TemporaryDirectory() as tmp:
            base = Path(tmp)
            fake_root = base / "checkout"
            local = fake_root / "build/open-toolchain/aarch64/sysroot"
            explicit = base / "explicit-sysroot"
            hermetic_tc = base / "hermetic-tc"
            hermetic_sysroot = hermetic_tc / "sysroot/aarch64-unknown-linux-musl"

            # Explicit VIOLET_MUSL_SYSROOT wins.
            self.assertEqual(
                repo_paths.musl_sysroot(fake_root, env={"VIOLET_MUSL_SYSROOT": str(explicit)}),
                explicit,
            )

            # Empty checkout falls back to its own default build path (not a sibling checkout).
            self.assertEqual(
                repo_paths.musl_sysroot(fake_root, env={"VIOLET_HERMETIC_TOOLCHAIN": "0"}),
                local.resolve(),
            )

            # Hermetic toolchain sysroot via VIOLET_TOOLCHAIN_DIR is used when local sysroot is absent.
            (hermetic_tc / "bin").mkdir(parents=True)
            (hermetic_sysroot / "lib").mkdir(parents=True)
            (hermetic_sysroot / "include").mkdir(parents=True)
            (hermetic_sysroot / "lib/libc.a").write_bytes(b"!<arch>\n")
            self.assertEqual(
                repo_paths.musl_sysroot(fake_root, env={"VIOLET_TOOLCHAIN_DIR": str(hermetic_tc)}),
                hermetic_sysroot,
            )

            # Local repo sysroot wins when populated.
            (local / "lib").mkdir(parents=True)
            (local / "lib/libc.a").write_bytes(b"!<arch>\n")
            self.assertEqual(
                repo_paths.musl_sysroot(fake_root, env={"VIOLET_TOOLCHAIN_DIR": str(hermetic_tc)}),
                local.resolve(),
            )

    def test_vulkan_include_and_fixture_rustc_preserve_overrides(self):
        with tempfile.TemporaryDirectory() as tmp:
            base = Path(tmp)
            fake_root = base / "checkout"
            custom_inc = base / "custom-vk-include"
            custom_lab = base / "custom-lab"
            mesa_inc = fake_root / "build/turnip-modern/mesa-26.3.3/include"

            self.assertEqual(
                repo_paths.vulkan_include_dir(fake_root, env={"VIOLET_VULKAN_INCLUDE": str(custom_inc)}),
                custom_inc,
            )
            self.assertEqual(
                repo_paths.vulkan_include_dir(fake_root, env={"VIOLET_VULKAN_LAB": str(custom_lab)}),
                custom_lab / ".tools/MoltenVK/MoltenVK/include",
            )
            (mesa_inc / "vulkan").mkdir(parents=True)
            (mesa_inc / "vulkan/vulkan.h").write_text("// header\n")
            self.assertEqual(
                repo_paths.vulkan_include_dir(fake_root, env={"VIOLET_VULKAN_LAB": str(custom_lab)}),
                mesa_inc.resolve(),
            )

            custom_rustc = base / "custom-rustc"
            self.assertEqual(
                repo_paths.fixture_rustc(fake_root, env={"VIOLET_HOST_RUSTC": str(custom_rustc)}),
                custom_rustc,
            )
            local_rustc = fake_root / "build/host-tools/rustup/toolchains/1.91.1-aarch64-apple-darwin/bin/rustc"
            local_rustc.parent.mkdir(parents=True)
            local_rustc.write_text("#!/bin/sh\n")
            self.assertEqual(repo_paths.fixture_rustc(fake_root, env={}), local_rustc.resolve())

    def _stage_isolated_checkout(self, checkout: Path, record_path: Path) -> Path:
        """Create an isolated repo layout with no private sibling directories."""
        for folder in ("tools/vulkan/app-client", "tools/vulkan/app-shader", "tools/vulkan/app-trust", "apps", "build"):
            (checkout / folder).mkdir(parents=True)
        for shipped in ("tools/vbundle.py", "tools/elf_check.py", "tools/vulkan/repo_paths.py", "tools/vulkan/app-client/build.py"):
            shutil.copy2(ROOT / shipped, checkout / shipped)
        (checkout / "apps/Cargo.lock").write_text("# the phone's versions\n")

        # Fake AArch64 static PIE ELF written by our stub compiler and checked by real elf_check.py.
        elf_fixture = checkout / "build/stub-aarch64.elf"
        elf_fixture.write_bytes(_minimal_aarch64_static_pie())
        self.assertEqual(elf_check.problems(elf_check.inspect(elf_fixture.read_bytes())), [])

        # Cargo writes down what it was given, and answers the fake program.
        _write_executable(
            checkout / "build/fake-cargo.py",
            f"""#!{sys.executable}
import json, os, re, shutil, sys
from pathlib import Path
manifest = Path("Cargo.toml").read_text()
name = re.search(r'^name = "(.*)"', manifest, re.M).group(1)
Path({str(record_path)!r}).write_text(json.dumps(dict(
    args=sys.argv[1:], manifest=manifest, lock=Path("Cargo.lock").read_text(),
    sources={{str(p.relative_to("src")): p.read_bytes().hex() for p in Path("src").rglob("*") if p.is_file()}})))
out = Path(os.environ["CARGO_TARGET_DIR"]) / "phone/release"
out.mkdir(parents=True, exist_ok=True)
shutil.copy2({str(elf_fixture)!r}, out / name)
""",
        )
        (checkout / "tools/build_initfs.py").write_text(
            f"""import os
NATIVE_TARGET = "phone"
NATIVE_FLAGS = ["--target", NATIVE_TARGET]
def native_env():
    return {str(checkout / 'build/fake-cargo.py')!r}, dict(os.environ, CARGO_TARGET_DIR={str(checkout / 'build/cargo')!r})
"""
        )

        # Stub offline AOT stages (no NDK, Mesa, spirv-cross, or private keys).
        (checkout / "tools/vulkan/app-shader/build.py").write_text(
            """import argparse, json
from pathlib import Path
p = argparse.ArgumentParser()
p.add_argument('--source', type=Path, required=True)
p.add_argument('--out', type=Path, required=True)
a = p.parse_args()
a.out.mkdir(parents=True, exist_ok=True)
(a.out / 'game.json').write_text(json.dumps({'ok': True}) + '\\n')
(a.out / 'scene.frag.spv').write_bytes(b'SPV0')
"""
        )
        (checkout / "tools/vulkan/app-trust/sign.py").write_text(
            """import sys
from pathlib import Path
Path(sys.argv[2]).write_bytes(b'VKS1A610' + bytes(range(64)))
"""
        )
        return checkout / "tools/vulkan/app-client/build.py"

    def test_app_client_build_in_isolation_without_private_siblings(self):
        with tempfile.TemporaryDirectory() as tmp:
            parent = Path(tmp).resolve()
            checkout = parent / "isolated-checkout"
            record_path = parent / "cargo.json"
            build_py = self._stage_isolated_checkout(checkout, record_path)

            app_src = parent / "sample-app"
            app_src.mkdir()
            game = "pub fn game() -> impl shader_games::games::Game { shader_games::games::Runner::new() }\n"
            (app_src / "game.rs").write_text(game)
            (app_src / "scene.frag").write_text("void main() {}\n")

            clean_env = {
                "PATH": os.environ.get("PATH", "/usr/bin:/bin"),
                "PYTHONDONTWRITEBYTECODE": "1",
            }

            def build(out, *extra):
                return subprocess.run([sys.executable, str(build_py), str(app_src), "--output", str(parent / out), *extra],
                                      env=clean_env, capture_output=True, text=True)

            res = build("out-clean")
            self.assertEqual(res.returncode, 0, res.stderr)
            record = json.loads(res.stdout)
            self.assertTrue(record["ok"])
            self.assertEqual(record["title"], "Sample App")
            self.assertFalse(record["tampered_signature"])
            self.assertFalse(record["user_game_executed_on_host"])
            self.assertFalse(record["deployed"])

            inspect = subprocess.run(
                [sys.executable, str(checkout / "tools/vbundle.py"), "--inspect", record["path"]],
                env=clean_env, capture_output=True, text=True,
            )
            self.assertEqual(inspect.returncode, 0, inspect.stderr)
            self.assertIn("0 bad", inspect.stdout)

            # The program is built for the phone, from the game as it is, on this checkout's crates.
            given = json.loads(record_path.read_text())
            program = b"VKS1A610" + bytes(range(64))
            self.assertEqual(given["args"][:4], ["build", "--release", "--target", "phone"])
            self.assertEqual(given["lock"], "# the phone's versions\n")
            self.assertIn(f'shadergames = {{ path = "{checkout}/tools/vulkan/games/shadergames" }}', given["manifest"])
            self.assertEqual(bytes.fromhex(given["sources"]["game.rs"]).decode(), game)
            self.assertEqual(bytes.fromhex(given["sources"]["app.vks"]), program)
            self.assertIn('name: "Sample App"', bytes.fromhex(given["sources"]["main.rs"]).decode())

            # Tamper mode still works in isolation: another app, and a program the phone refuses.
            res_tamper = build("out-tamper", "--tamper-signature")
            self.assertEqual(res_tamper.returncode, 0, res_tamper.stderr)
            tamper_rec = json.loads(res_tamper.stdout)
            self.assertTrue(tamper_rec["tampered_signature"])
            self.assertTrue(tamper_rec["app_id"].startswith("vkbad"))
            self.assertNotEqual(tamper_rec["program_sha256"], tamper_rec["signed_program_sha256"])
            self.assertEqual(bytes.fromhex(json.loads(record_path.read_text())["sources"]["app.vks"]),
                             program[:-1] + bytes([program[-1] ^ 1]))

            # What it does not take: a folder without the game, its own main.rs, an output that exists.
            self.assertIn("already exists", build("out-clean").stderr)
            (app_src / "main.rs").write_text("fn main() {}\n")
            self.assertIn("main.rs", build("out-main").stderr)
            (app_src / "main.rs").unlink()
            (app_src / "game.rs").unlink()
            self.assertIn("needs game.rs and scene.frag", build("out-nothing").stderr)
            self.assertFalse((parent / "out-nothing").exists())

    def test_the_rust_rules_answer_the_c_tools(self):
        """game_rules.py: every example's rules through the functions the C renderer calls."""
        import ctypes
        import game_rules
        examples = sorted(p.parent.name for p in game_rules.EXAMPLES.glob("*/scene.frag"))
        self.assertEqual(examples, sorted(p.parent.name for p in game_rules.EXAMPLES.glob("*/game.rs")))
        for name, rules in game_rules.RULES.items():
            with self.subTest(game=name), tempfile.TemporaryDirectory() as tmp:
                lib = ctypes.CDLL(str(game_rules.library(rules, tmp, "cdylib")))
                lib.game_update.argtypes = [ctypes.c_float, ctypes.c_float, ctypes.c_float, ctypes.c_int]
                lib.game_uniforms.argtypes = [ctypes.POINTER(ctypes.c_float)]
                numbers = (ctypes.c_float * 12)()

                def state():
                    lib.game_uniforms(numbers)
                    return list(numbers)
                lib.game_reset()
                start = state()
                for _ in range(2000):
                    lib.game_update(0.05, 0.1, 0.5, 1)
                self.assertNotEqual(state(), start)
                self.assertEqual(lib.game_over(), 1)
                self.assertGreaterEqual(lib.game_score(), 0)
                lib.game_reset()
                self.assertEqual((state(), lib.game_over(), lib.game_score()), (start, 0, 0))

    def test_repo_paths_extended_helpers_and_overrides(self):
        with tempfile.TemporaryDirectory() as tmp:
            root = (Path(tmp) / "repo").resolve()
            root.mkdir()
            (root / "tools").mkdir()
            (root / "tools/vulkan").mkdir()

            self.assertEqual(repo_paths.turnip_modern_dir(root, {}), root / "build/turnip-modern")
            self.assertEqual(
                repo_paths.turnip_modern_dir(root, {"VIOLET_TURNIP_MODERN_DIR": "/opt/turnip"}),
                Path("/opt/turnip"),
            )
            self.assertEqual(repo_paths.vulkan_cross_dir(root, {}), root / "build/vulkan-cross")
            self.assertEqual(
                repo_paths.vulkan_cross_dir(root, {"VIOLET_VULKAN_CROSS_DIR": "/opt/vcross"}),
                Path("/opt/vcross"),
            )
            self.assertEqual(
                repo_paths.shader_tools_dir(root, {"VIOLET_SHADER_TOOLS": "/opt/shaders"}),
                Path("/opt/shaders"),
            )
            self.assertEqual(
                repo_paths.ninja_bin(root, {"VIOLET_NINJA": "/opt/ninja"}),
                Path("/opt/ninja"),
            )
            self.assertEqual(
                repo_paths.llvm_ar_bin(root, {"VIOLET_LLVM_AR": "/opt/llvm-ar"}),
                Path("/opt/llvm-ar"),
            )
            # PATH tools keep their unresolved folder, and only count as a pair.
            brew = Path(tmp) / "brew"
            (brew / "bin").mkdir(parents=True)
            for tool in ("glslc", "spirv-val"):
                cellar = brew / "Cellar" / tool
                cellar.mkdir(parents=True)
                (cellar / tool).write_text("#!/bin/sh\n")
                (cellar / tool).chmod(0o755)
                (brew / "bin" / tool).symlink_to(cellar / tool)
            missing = Path(tmp) / "missing"
            pinned = Path(tmp) / "pinned"
            pinned.mkdir()
            (pinned / "glslc").write_text("")
            ndk = Path(tmp) / "ndk"
            (ndk / "shader-tools/darwin-x86_64").mkdir(parents=True)
            (ndk / "shader-tools/darwin-x86_64/glslc").write_text("")
            with mock.patch.object(repo_paths, "PINNED_SHADER_TOOLS", missing):
                path_env = {"PATH": str(brew / "bin")}
                self.assertEqual(repo_paths.shader_tools_dir(root, path_env), brew / "bin")
                (brew / "bin/spirv-val").unlink()
                self.assertEqual(repo_paths.shader_tools_dir(root, path_env), missing)
                ndk_env = {"ANDROID_NDK_HOME": str(ndk)}
                self.assertEqual(repo_paths.shader_tools_dir(root, ndk_env), ndk / "shader-tools/darwin-x86_64")
            with mock.patch.object(repo_paths, "PINNED_SHADER_TOOLS", pinned):
                self.assertEqual(repo_paths.shader_tools_dir(root, ndk_env), pinned)
            # A headers-only VULKAN_SDK must not hide a complete MoltenVK.
            sdk = Path(tmp) / "sdk"
            (sdk / "include/vulkan").mkdir(parents=True)
            (sdk / "include/vulkan/vulkan.h").write_text("")
            lab_env = {"VULKAN_SDK": str(sdk), "VIOLET_VULKAN_LAB": "/opt/lab"}
            self.assertEqual(repo_paths.moltenvk_dir(root, lab_env), Path("/opt/lab/.tools/MoltenVK/MoltenVK"))
            self.assertTrue(repo_paths.ninja_bin(root, {"VIOLET_NINJA": "./nj"}).is_absolute())
            # Ancestor include discovery beside VIOLET_VULKAN_LIBRARY (Python 3.9+ safe).
            mvk_root = Path(tmp) / "mvk"
            (mvk_root / "include/vulkan").mkdir(parents=True)
            (mvk_root / "include/vulkan/vulkan.h").write_text("// vk\n")
            dylib = mvk_root / "dynamic/dylib/macOS/libMoltenVK.dylib"
            dylib.parent.mkdir(parents=True)
            dylib.write_bytes(b"")
            env = {"VIOLET_VULKAN_LIBRARY": str(dylib)}
            self.assertEqual(repo_paths.moltenvk_dylib(root, env), dylib)
            self.assertEqual(repo_paths.vulkan_include_dir(root, env), (mvk_root / "include").resolve())

    def test_signer_recompile_ignores_caller_tools(self):
        spec = importlib.util.spec_from_file_location("violet_vulkan_sign", ROOT / "tools/vulkan/app-trust/sign.py")
        with mock.patch.object(sys, "path", [str(ROOT / "tools/vulkan/app-trust"), *sys.path]):
            sign = importlib.util.module_from_spec(spec)
            spec.loader.exec_module(sign)
        with tempfile.TemporaryDirectory() as tmp:
            capture = Path(tmp)
            (capture / "scene.frag").write_text("")
            hostile = {name: "/evil" for name in (
                "VIOLET_SHADER_TOOLS", "VIOLET_NINJA", "VIOLET_TOOLS_DIR", "VIOLET_TOOLCHAIN_DIR",
                "VIOLET_VULKAN_INCLUDE", "VIOLET_TURNIP_MODERN_DIR", "VULKAN_SDK", "ANDROID_NDK_HOME")}
            with mock.patch.dict(os.environ, hostile), mock.patch.object(sign, "ROOT", capture):
                with self.assertRaisesRegex(ValueError, "signing needs the offline Turnip build"):
                    sign.recompile_env()
            (capture / "build/turnip-modern/mbuild").mkdir(parents=True)
            with mock.patch.dict(os.environ, hostile), mock.patch.object(sign, "ROOT", capture), \
                    mock.patch.object(sign, "identity", return_value=(None, None)), \
                    mock.patch.object(sign.subprocess, "run", side_effect=InterruptedError) as run:
                with self.assertRaises(InterruptedError):
                    sign.sign_capture(capture, capture / "out.vks")
            env = run.call_args.kwargs["env"]
            self.assertNotIn("/evil", env.values())
            self.assertEqual(env["VIOLET_SHADER_TOOLS"], str(repo_paths.PINNED_SHADER_TOOLS))

    def test_pure_python_spirv_reflector_accepts_shipped_and_rejects_bad_abi(self):
        st = repo_paths.shader_tools_dir(ROOT)
        if not ((st / "glslc").is_file() and (st / "spirv-val").is_file()):
            self.skipTest("glslc / spirv-val not present")
        spec = importlib.util.spec_from_file_location("violet_vulkan_author", ROOT / "tools/vulkan/custom/author.py")
        author = importlib.util.module_from_spec(spec)
        spec.loader.exec_module(author)

        with tempfile.TemporaryDirectory() as tmp:
            td = Path(tmp)
            # Shipped shaders validate without spirv-cross or VioletOS-vulkan-lab.
            for name in ("tide-run", "prism-aurora"):
                src = ROOT / "tools/vulkan/app-shader/examples" / name / "scene.frag"
                spv, res = author.validate(src, td / name)
                self.assertTrue(spv.is_file())
                self.assertEqual(res["shader_target"], "Vulkan1.3")

            bad_cases = {
                "user_input": """#version 450
layout(location = 0) in vec2 uv;
layout(location = 0) out vec4 fragColor;
layout(push_constant) uniform PC { vec4 a; vec4 b; vec4 c; vec4 d; } pc;
void main() { fragColor = vec4(uv, pc.a.xy); }
""",
                "ubo": """#version 450
layout(set = 0, binding = 0) uniform UBO { vec4 x; } u;
layout(location = 0) out vec4 fragColor;
layout(push_constant) uniform PC { vec4 a; vec4 b; vec4 c; vec4 d; } pc;
void main() { fragColor = u.x + pc.a; }
""",
                "wrong_push_count": """#version 450
layout(location = 0) out vec4 fragColor;
layout(push_constant) uniform PC { vec4 a; vec4 b; vec4 c; } pc;
void main() { fragColor = pc.a; }
""",
                "wrong_output_location": """#version 450
layout(location = 1) out vec4 fragColor;
layout(push_constant) uniform PC { vec4 a; vec4 b; vec4 c; vec4 d; } pc;
void main() { fragColor = pc.a; }
""",
                "push_array": """#version 450
layout(location = 0) out vec4 fragColor;
layout(push_constant) uniform PC { vec4 a[4]; } pc;
void main() { fragColor = pc.a[0]; }
""",
                "include_directive": """#version 450
#include "evil.glsl"
layout(location = 0) out vec4 fragColor;
void main() { fragColor = vec4(1.0); }
""",
            }
            for label, code in bad_cases.items():
                frag = td / f"{label}.frag"
                frag.write_text(code)
                with self.subTest(case=label), self.assertRaises(ValueError):
                    author.validate(frag, td / f"out-{label}")


if __name__ == "__main__":
    unittest.main()
