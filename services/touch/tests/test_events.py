"""Touch's loop and its watchdog on the host, once for each board (make test-unit; about a second).

The loop differs by board (cfgs), so events_test.rs is compiled four times, over a driver, a kernel
and a clock that the tests drive.
"""
from concurrent.futures import ThreadPoolExecutor
import os
from pathlib import Path
import subprocess
import tempfile
import unittest

HERE = Path(__file__).resolve().parent
BOARDS = ("qemu_board", "moto_board", "fogona_board", "pixel_board")


class Events(unittest.TestCase):
    def test_the_loop_on_every_board(self):
        with tempfile.TemporaryDirectory(prefix="violet-touch-") as work:
            def job(board):
                program = Path(work) / board
                build = subprocess.run([os.environ.get("RUSTC") or "rustc", "--edition=2021", "--test", "--cfg", board, "-Dwarnings",
                                        "--check-cfg", "cfg(test, " + ", ".join(BOARDS) + ")", str(HERE / "events_test.rs"), "-o", str(program)],
                                       capture_output=True, text=True)
                if build.returncode:
                    return board, build
                # One at a time: Touch is one thread with one watchdog.
                return board, subprocess.run([str(program), "--test-threads=1", "--quiet"], capture_output=True, text=True)
            with ThreadPoolExecutor(len(BOARDS)) as pool:
                for board, run in pool.map(job, BOARDS):
                    with self.subTest(board):
                        self.assertEqual(run.returncode, 0, run.stdout + run.stderr)


if __name__ == "__main__":
    unittest.main()
