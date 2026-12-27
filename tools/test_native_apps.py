"""An app's code uses nothing that only fails once it runs without Linux.

A native app has Rust's own standard library, built for `aarch64-unknown-hermit`. Most of
what that lacks does not compile there. These compile, and then always fail or stop the
program: `violet::os` (apps/lib/violet/src/os.rs) has what VioletOS offers in their place."""
from pathlib import Path
import re
import unittest

APPS = Path(__file__).resolve().parents[1] / "apps"
REFUSED = re.compile(
    r"\bfs::rename\(|\b(?:remove_dir_all|canonicalize|set_permissions|read_link|hard_link|symlink|temp_dir|current_dir|"
    r"current_exe|home_dir)\(|\.set_len\(|\bprocess::(?:id\b|Command)|\bCommand::new\(|\bos::unix\b")
# Not native apps: Linux programs (they try what Violet Shield stops), and the Mac's window.
LINUX = {"shield-demo"}
MAC = {"mac_host.rs", "build.rs", "os.rs"}


def shipped(source):
    """The lines of a file that are in an app: not comments, and not its tests."""
    skip = None
    for number, line in enumerate(source.splitlines(), 1):
        indent = len(line) - len(line.lstrip())
        if skip is not None:
            # To the end of the item: a line as far left as its attribute that closes it.
            if indent == skip and re.match(r"\s*(?:\}|(?:pub )?(?:mod|use)\b.*;)", line):
                skip = None
            continue
        if re.match(r"\s*#\[cfg\((?:all\()?test\b", line):
            skip = indent
            continue
        yield number, line.split("//", 1)[0]


def test_modules(files):
    """Files that are a module only of the tests (`#[cfg(test)] mod name;`)."""
    declared = re.compile(r"#\[cfg\(test\)\]\s*(?:#\[path = \"([^\"]+)\"\]\s*)?mod (\w+);")
    return {p.parent / (path or f"{name}.rs") for p in files for path, name in declared.findall(p.read_text())}


class NativeApps(unittest.TestCase):
    def test_nothing_that_only_fails_on_the_phone(self):
        files = [p for p in APPS.rglob("*.rs") if not LINUX & set(p.parts) and p.name not in MAC and not {"tests", "examples", "target"} & set(p.parts)]
        files = sorted(set(files) - test_modules(files))
        self.assertGreater(len(files), 100)
        found = [f"{p.relative_to(APPS)}:{n}: {line.strip()}" for p in files for n, line in shipped(p.read_text()) if REFUSED.search(line)]
        self.assertEqual(found, [], "use violet::os, which works in every build of an app")

    def test_it_would_see_one(self):
        source = "fn a() {\n    fs::rename(x, y)?;\n}\n#[cfg(test)]\nmod tests {\n    fn b() {\n        fs::rename(x, y);\n    }\n}\nlet n = std::process::id();\n"
        self.assertEqual([n for n, line in shipped(source) if REFUSED.search(line)], [2, 10])
        self.assertIsNone(REFUSED.search("violet::os::rename(x, y)?; violet::os::pid(); home.rename(&a, &b)"))


if __name__ == "__main__":
    unittest.main()
