#!/usr/bin/env python3
"""Check that the models built into Haarness for each compatible provider are still served.

    python3 scripts/check-provider-models.py          # report; exit 1 when a built-in model is gone
    python3 scripts/check-provider-models.py groq xai # only these providers

`COMPAT_PRESETS` in `crates/haarness-providers/src/lib.rs` names a few models per provider. They stand in for the
provider's own list until that has been read, so the first of them is what a newly connected provider starts a chat
on. Providers retire models on their own schedule, and a version already installed keeps the ones it was built with:
run this before every release, and replace what it reports.

A provider that lists its models to anyone is asked itself. The others need a key, so models.dev's public catalogue
answers for them. A provider neither can answer for is named as not checked, which does not fail the run. Only
public lists are read, without a key.
"""
import json
import re
import sys
import urllib.error
import urllib.request
from pathlib import Path

ROOT = Path(__file__).resolve().parent.parent
PRESETS = ROOT / "crates/haarness-providers/src/lib.rs"
CATALOGUE = "https://models.dev/api.json"


def presets(source):
    """Each preset's id, base URL and model ids, read from the Rust table."""
    body = source[source.index("pub const COMPAT_PRESETS") :]
    body = re.sub(r"(?m)^\s*//.*$", "", body[: body.index("\n];")])
    found = []
    for call in re.findall(r"\n    preset\w*\((.*?)\n    \),", body, re.S):
        strings = re.findall(r'"([^"]*)"', call)
        base = next(text for text in strings if text.startswith("http"))
        models = re.findall(r'"([^"]*)"', re.findall(r"&\[(.*?)\]", call, re.S)[-1])
        found.append((strings[0], base, models))
    return found


def fetch(url):
    request = urllib.request.Request(url, headers={"User-Agent": "model-list-check"})
    with urllib.request.urlopen(request, timeout=30) as response:
        return json.load(response)


def own_list(base):
    """The ids the provider lists to anyone, or None when it wants a key or lists nothing usable."""
    try:
        listed = fetch(f"{base}/models")
    except (OSError, ValueError):
        return None
    entries = listed.get("data") if isinstance(listed, dict) else listed
    ids = {entry["id"] for entry in entries or [] if isinstance(entry, dict) and "id" in entry}
    return ids or None


def main():
    only = set(sys.argv[1:])
    table = presets(PRESETS.read_text())
    unknown = only - {provider for provider, _, _ in table}
    if unknown:
        sys.exit(f"no such provider: {', '.join(sorted(unknown))}")
    catalogue = fetch(CATALOGUE)
    gone = 0
    for provider, base, models in table:
        if only and provider not in only:
            continue
        ids, source = own_list(base), "its own list"
        described = catalogue.get(provider, {}).get("models", {})
        if ids is None:
            ids, source = set(described), "models.dev"
        if not ids:
            print(f"  {provider}: not checked, no public list")
            continue
        for model in models:
            if model not in ids:
                gone += 1
                print(f"! {provider}: {model} is not in {source}")
            elif described.get(model, {}).get("status") == "deprecated":
                print(f"  {provider}: {model} is deprecated (models.dev); replace it soon")
        if all(model in ids for model in models):
            print(f"  {provider}: ok ({source})")
    if gone:
        sys.exit(f"{gone} built-in model(s) are gone: replace them in {PRESETS.relative_to(ROOT)}")


if __name__ == "__main__":
    main()
