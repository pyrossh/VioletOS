"""Pre-flight static linter, parser, and auto-fixer for generated Rust apps."""
from __future__ import annotations

import json
import re
from dataclasses import dataclass


@dataclass
class ParsedOutput:
    name: str
    title: str
    caps: list[str]
    code: str


_FENCE_RE = re.compile(r"```([a-zA-Z0-9_-]*)\n(.*?)```", re.DOTALL)
_SLUG_RE = re.compile(r"[^a-z0-9_-]+")


def sanitize_name(raw: str, fallback: str = "app") -> str:
    """The app's folder, package and phone name. Cargo takes no name that starts with a digit."""
    slug = _SLUG_RE.sub("", (raw or "").lower().replace(" ", "-")).strip("-_")
    if slug[:1].isdigit():
        slug = "app" + slug
    return slug[:12].strip("-_") or fallback[:12]


def parse_model_output(text: str, fallback_name: str = "app", fallback_title: str = "App") -> ParsedOutput:
    """Extract META JSON + CODE block from a single-shot Inkling response."""
    blocks = _FENCE_RE.findall(text or "")
    meta: dict = {}
    code = ""

    for tag, body in blocks:
        t = tag.strip().lower()
        b = body.strip()
        if t == "json" and not meta:
            try:
                parsed = json.loads(b)
                if isinstance(parsed, dict):
                    meta = parsed
            except ValueError:
                pass
        elif t in ("rust", "rs") or (not code and "fn main" in b):
            code = b

    # Fallback if model emitted raw code without fences
    if not code and text:
        stripped = text.strip()
        if "fn main" in stripped:
            code = stripped

    name = sanitize_name(str(meta.get("name") or fallback_name), fallback_name)
    title = str(meta.get("title") or fallback_title).strip() or fallback_title
    raw_caps = meta.get("caps") or []
    caps = [str(c).strip() for c in raw_caps if str(c).strip() in ("net", "mic", "camera", "audio-out", "bluetooth")]
    return ParsedOutput(name=name, title=title, caps=caps, code=code)


def lint_and_fix_rust(code: str, caps: list[str]) -> tuple[str, list[str], str | None]:
    """Deterministically validate and fix common Rust slips before spawning cargo."""
    if not code.strip():
        return code, caps, "Empty Rust source"

    fixed = code.strip() + "\n"
    if "fn main" not in fixed:
        return fixed, caps, "Missing fn main() in Rust source"

    caps_out = list(dict.fromkeys(caps))
    if ("violet::http" in fixed or "http::get" in fixed or "http::post" in fixed) and "net" not in caps_out:
        caps_out.append("net")

    return fixed, caps_out, None
