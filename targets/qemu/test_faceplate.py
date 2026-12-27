"""Run the native Faceplate viewer on a fresh emulator disk."""
import os
from pathlib import Path
import sys
import tempfile

ROOT = Path(__file__).resolve().parents[2]
sys.path.insert(0, str(ROOT / "tools"))
import run


def main():
    viewer = Path(__file__).with_name("faceplate_viewer.py").resolve()
    if "FACEPLATE_IMAGE" in os.environ:
        run.IMAGE = Path(os.environ["FACEPLATE_IMAGE"]).resolve()
    with tempfile.TemporaryDirectory(prefix="faceplate-tests-") as temp:
        os.environ["VIOLET_EMULATOR_DISK"] = str(Path(temp) / "fresh.disk")
        return run.main(str(viewer))


if __name__ == "__main__":
    sys.exit(main())
