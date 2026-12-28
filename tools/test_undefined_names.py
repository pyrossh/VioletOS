"""No build tool uses a name that nothing defines. Some of their branches run only with a phone maker's
firmware at hand, which neither CI nor most Macs have, so a slip there would show at the next release."""
import builtins
import subprocess
import symtable
import unittest
from pathlib import Path

REPO = Path(__file__).resolve().parents[1]
KNOWN = {*dir(builtins), "__file__", "__conditional_annotations__"}


def tables(table):
    yield table
    for child in table.get_children():
        yield from tables(child)


def undefined(text, path="text"):
    top = symtable.symtable(text, path, "exec")
    defined = {s.get_name() for s in top.get_symbols() if s.is_assigned() or s.is_imported() or s.is_namespace()}
    defined |= {s.get_name() for t in tables(top) for s in t.get_symbols() if s.is_declared_global() and s.is_assigned()}
    return sorted({f"{path}: {s.get_name()} in {t.get_name()}" for t in tables(top) for s in t.get_symbols()
                   if s.is_referenced() and s.is_global() and s.get_name() not in defined | KNOWN})


class UndefinedNames(unittest.TestCase):
    def test_it_finds_one(self):
        self.assertEqual(undefined("import os\ndef f(a):\n    b = os.name\n    def g(): return a + b + c\n"), ["text: c in g"])
        self.assertEqual(undefined("def f():\n    global a\n    a = 1\ndef g(): return [a for _ in range(2)]\n"), [])

    def test_the_tools_have_none(self):
        # The benchmark's own are what a language model wrote.
        listed = subprocess.check_output(["git", "ls-files", "-z", "*.py", ":!benchmarks"], cwd=REPO, text=True)
        paths = [p for p in listed.split("\0") if p and (REPO / p).is_file()]
        self.assertGreater(len(paths), 100)
        self.assertEqual([slip for p in paths for slip in undefined((REPO / p).read_text(), p)], [])


if __name__ == "__main__":
    unittest.main()
