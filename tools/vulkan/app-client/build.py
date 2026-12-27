#!/usr/bin/env python3
"""Experimental locally signed app shaders; cross-compile only, never deploy."""
import argparse
import hashlib
import json
import shutil
import subprocess
import sys
import tempfile
import time
from pathlib import Path

ROOT = Path(__file__).resolve().parents[3]

def sha(data):
    return hashlib.sha256(data).hexdigest()

# The app: its rules, its picture's signed program, and the client every shader game has.
CARGO = """[package]
name = "{name}"
version = "0.1.0"
edition = "2021"

[workspace]

[dependencies]
shadergames = {{ path = {games} }}
violet = {{ path = {violet} }}

[profile.release]
opt-level = 3
lto = true
codegen-units = 1
panic = "abort"
strip = true
"""
MAIN = """//! Written by tools/vulkan/app-client/build.py.
mod game;
use shader_games::client::{{run, Entry, Program}};

fn main() {{
    let entry = Entry {{
        name: {title},
        hint: "",
        game: || Box::new(game::game()),
        program: Some(Program::Signed(include_bytes!("app.vks"))),
        scene: None,
    }};
    if let Err(e) = run(&entry) {{
        println!("{name}: {{e}}");
        std::process::exit(1);
    }}
}}
"""

def quoted(text):
    """A string of TOML and of Rust."""
    if not str(text).isprintable():
        raise ValueError('A name or path has unprintable characters')
    return '"' + str(text).replace('\\', '\\\\').replace('"', '\\"') + '"'

def snapshot(source, target):
    if source.is_symlink() or not source.is_dir():
        raise ValueError('App source must be a local directory')
    files = []
    total = 0
    for path in source.rglob('*'):
        if path.is_symlink():
            raise ValueError('Source symlinks are unsupported')
        if path.is_file() and path.suffix in ('.rs', '.frag', '.json', '.txt'):
            total += path.stat().st_size
            files.append(path)
    if total > 16 * 1024 * 1024:
        raise ValueError('App source exceeds 16 MiB')
    for name in ('game.rs', 'scene.frag'):
        if not (source / name).is_file():
            raise ValueError('App source needs game.rs and scene.frag')
    if (source / 'main.rs').exists():
        raise ValueError('App source has a main.rs; the builder writes that')
    for path in files:
        dest = target / path.relative_to(source)
        dest.parent.mkdir(parents=True, exist_ok=True)
        shutil.copyfile(path, dest)
    return {str(p.relative_to(target)): sha(p.read_bytes()) for p in target.rglob('*') if p.is_file()}

def compile_app(stage, copied, app_id, title, program):
    """The app as a program of the phone, built as the image builds its own."""
    import build_initfs
    crate = stage / 'crate'
    shutil.copytree(copied, crate / 'src')
    (crate / 'src/app.vks').write_bytes(program)
    (crate / 'src/main.rs').write_text(MAIN.format(name=app_id, title=quoted(title)))
    (crate / 'Cargo.toml').write_text(CARGO.format(
        name=app_id, games=quoted(ROOT / 'tools/vulkan/games/shadergames'), violet=quoted(ROOT / 'apps/lib/violet')))
    # The versions of the phone's own apps.
    shutil.copyfile(ROOT / 'apps/Cargo.lock', crate / 'Cargo.lock')
    cargo, env = build_initfs.native_env()
    subprocess.run([str(cargo), 'build', '--release', *build_initfs.NATIVE_FLAGS, '--features', 'violet/image-fonts'],
                   cwd=crate, env=env, check=True, stdout=sys.stderr)
    return Path(env['CARGO_TARGET_DIR']) / build_initfs.NATIVE_TARGET / 'release' / app_id

def build(source, output, tamper=False):
    output = output.absolute()
    if output.exists():
        raise ValueError('Output already exists; choose a fresh output folder')
    source = source.resolve()
    for tool in (ROOT / 'tools/vulkan/app-shader/build.py', ROOT / 'tools/vulkan/app-trust/sign.py'):
        if not tool.is_file():
            raise ValueError('Required trusted local AOT tool missing: ' + str(tool))
    output.parent.mkdir(parents=True, exist_ok=True)
    start = time.monotonic()
    with tempfile.TemporaryDirectory(prefix='.vulkan-app-', dir=output.parent) as temp:
        stage = Path(temp)
        copied = stage / 'source'
        copied.mkdir()
        sources = snapshot(source, copied)
        capture = stage / 'capture'
        subprocess.run([sys.executable, str(ROOT / 'tools/vulkan/app-shader/build.py'),
                        '--source', str(copied), '--out', str(capture)], check=True, stdout=sys.stderr)
        captured = time.monotonic()
        signed = stage / 'app.vks'
        subprocess.run([sys.executable, str(ROOT / 'tools/vulkan/app-trust/sign.py'),
                        str(capture), str(signed)], check=True, stdout=sys.stderr)
        original_program = signed.read_bytes()
        if not original_program or len(original_program) > 65536:
            raise ValueError('Signed app program exceeds GPU upload limit')
        program = bytearray(original_program)
        if tamper:
            program[-1] ^= 1
        signed.write_bytes(program)
        signing_done = time.monotonic()
        sys.path.insert(0, str(ROOT / 'tools/vulkan'))
        import repo_paths
        repo_paths.add_tools_path(ROOT)
        import vbundle, elf_check
        app_id = ('vkbad' if tamper else 'vkapp') + sha(str(source).encode())[:12]
        name = copied / 'app.txt'
        title = (name.read_text().strip() if name.is_file() else '') or source.name.replace('-', ' ').title()
        binary = compile_app(stage, copied, app_id, title, bytes(program))
        data = binary.read_bytes()
        problems = elf_check.problems(elf_check.inspect(data))
        if problems:
            raise ValueError('Violet loader refused: ' + str(problems))
        result = stage / 'result'
        result.mkdir()
        shutil.copy2(binary, result / app_id)
        bundle_dir = stage / 'bundle'
        bundle_dir.mkdir()
        (bundle_dir / 'main').write_bytes(data)
        (bundle_dir / 'main').chmod(0o755)
        bundle = vbundle.pack_bundle(bundle_dir, 'main', '')
        (result / (app_id + '.vbdl')).write_bytes(bundle)
        for src, name in [(signed, 'app.vks'), (capture / 'game.json', 'capture.json'),
                          (capture / 'scene.frag.spv', 'scene.frag.spv')]:
            shutil.copy2(src, result / name)
        record = dict(ok=True, experimental=True, app_id=app_id, title=title, pipeline=5, source=str(source),
                      sources=sources, tampered_signature=tamper, program_sha256=sha(program),
                      signed_program_sha256=sha(original_program),
                      path=str(output / (app_id + '.vbdl')), sha256=sha(bundle), bytes=len(data),
                      seconds=round(time.monotonic() - start, 4),
                      capture_seconds=round(captured-start, 4),
                      sign_seconds=round(signing_done-captured, 4),
                      user_game_executed_on_host=False, deployed=False)
        (result / 'build.json').write_text(json.dumps(record, indent=2) + '\n')
        if output.exists():
            raise ValueError('Output appeared during build; refusing to replace it')
        result.rename(output)
    return record

if __name__ == '__main__':
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument('source', type=Path)
    parser.add_argument('--output', required=True, type=Path)
    parser.add_argument('--tamper-signature', action='store_true', help='Negative test only: corrupt signed upload in a separate build')
    args = parser.parse_args()
    try:
        print(json.dumps(build(args.source, args.output, args.tamper_signature)))
    except (ValueError, OSError, subprocess.CalledProcessError) as error:
        raise SystemExit(str(error))
