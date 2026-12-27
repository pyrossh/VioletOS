"""A game's rules in Rust as a library for the Vulkan tools of the Mac (game_rules.rs)."""
import json
import subprocess
import sys
from pathlib import Path

HERE = Path(__file__).resolve().parent
ROOT = HERE.parents[1]
EXAMPLES = ROOT / "tools/vulkan/app-shader/examples"
# The image's own programs draw these three; their rules are those of the examples.
RULES = {
    "neon-run": EXAMPLES / "tide-run/game.rs",
    "prism-bounce": EXAMPLES / "prism-aurora/game.rs",
    "moon-lander-vk": EXAMPLES / "moon-lacuna/game.rs",
}


def library(rules, out, kind="staticlib"):
    """Build `rules`, a game.rs with `pub fn game() -> impl Game`, in the folder `out`."""
    sys.path.insert(0, str(ROOT / "tools"))
    import violet_toolchain as tc
    rustc = tc.find_rustc("aarch64-apple-darwin" if sys.platform == "darwin" else "aarch64-unknown-linux-gnu", repo=ROOT)
    if rustc is None:
        raise ValueError("The games are Rust: install the toolchain (tools/violet_toolchain.py)")
    out = Path(out).resolve()
    root = out / "rules_root.rs"
    parts = [("pub ", HERE / "games/shadergames/src/games.rs", "games"), ("", Path(rules).resolve(), "rules"), ("", HERE / "game_rules.rs", "calls")]
    # JSON's string of a path is Rust's too.
    root.write_text("#![allow(dead_code)]\nextern crate self as shader_games;\n" + "".join(
        f"#[path = {json.dumps(str(path), ensure_ascii=False)}]\n{public}mod {name};\n" for public, path, name in parts))
    built = out / ("libgame_rules.a" if kind == "staticlib" else "libgame_rules.dylib")
    run = subprocess.run([str(rustc), "--edition", "2021", "-O", "-C", "panic=abort", "--crate-type", kind, str(root), "-o", str(built)],
                         capture_output=True, text=True)
    if run.returncode:
        raise ValueError(run.stderr[-3000:])
    return built
