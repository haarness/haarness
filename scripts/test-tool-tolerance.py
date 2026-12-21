#!/usr/bin/env python3
"""Tool calls that read a model's slips the way it meant them, through a real daemon.

Drives an isolated workspace daemon with the echo provider (no paid model), and
checks each call's result as the chat records it (`is_error` included):

- output: `bash_output` reads a background command that exited non-zero, waits
  for it with a wait longer than the longest (cut to it), finds a line with a
  pattern that is no regular expression (looked for as written), and takes
  the id under another agent's field name (`bash_id`). None of it is an error.
- record: after the daemon restarts, a command it no longer follows is
  answered from the chat's record (how it ended and the end of its output),
  and an id the chat never had is refused with the commands it has.
- patch: an apply_patch hunk whose context recurs goes to the first place
  after the hunk before it, as Codex applies it; a first hunk that names no
  place where its lines recur is refused with the lines it could mean.
- locators: an `@@` locator that is part of a longer name (`class Foo` in
  `class FooBar:`) steers no hunk: it names the line it begins as a whole
  name, and one that is only part of several lines, or a later hunk's
  misspelt one, is refused with the lines the hunk could mean; nothing is
  written.
- passed locators: a second `@@ def start():` for a second change in
  `start` applies there; one whose lines are past the end of `start` (in
  `stop` and `restart`), a locator only a comment before the cursor holds
  or one that is part of two earlier lines are refused, and so is one
  whose next lines are indented with spaces where `start` has a tab;
  nothing is written. A hunk whose lines are only above the line its locator names
  is refused; one that reaches it (a decorator) applies. A locator held
  only inside a longer name in one line names no line.
- indentation: a hunk indented two spaces a level where the file has four
  is refused when it adds lines (how deep they go is unsure), and the file
  is left as it was.
- edit: an edit whose old text has other indentation than the file's is
  made in the one place it means, the new text indented as the file is; an
  old whose blank space around it says it is a line of its own is not found
  at the end of another line.
- wrapper: a call written inside a tool's arguments (`{"name": ..., "arguments":
  "{...}"}`) runs as the call it holds; one naming another tool is refused.
"""
import json
import os
from pathlib import Path
import subprocess
import tempfile
import time
import urllib.error
import urllib.request
import uuid

import e2e_scratch
from e2e_env import ISOLATED

REPO = Path(__file__).resolve().parents[1]
BINARY = Path(os.environ.get("HAARNESS_BIN", REPO / "target/debug/haarness")).resolve()

root = Path(tempfile.mkdtemp(prefix="haarness-tool-tolerance-")).resolve()
home, workspace = root / "home", root / "workspace"
home.mkdir()
(workspace / ".haarness").mkdir(parents=True)
(workspace / ".haarness/config.toml").write_text(
    '[defaults]\nprovider="echo"\nmodel="echo-1"\n[permissions]\nbash="allow"\nedit="allow"\n[lsp]\nenabled=false\n'
    "[execution]\nshell_timeout_ms=30000\n")
env = {**ISOLATED, "PATH": "/usr/bin:/bin:/usr/sbin:/sbin", "HOME": str(home), "HAARNESS_HOME": str(home),
       "HAARNESS_DATA_DIR": str(root / "data"), "USER": os.environ.get("USER", "fixture"), "LANG": "en_US.UTF-8",
       "HAARNESS_TEST_PROVIDER": "1"}
args = [str(BINARY), "--workspace", str(workspace), "--trust-project"]
connection = {}
passed = 0


def run(command, **kwargs):
    return subprocess.run(command, check=True, capture_output=True, text=True, **kwargs).stdout


def until(check, label, timeout=30):
    deadline = time.monotonic() + timeout
    while time.monotonic() < deadline:
        value = check()
        if value:
            return value
        time.sleep(0.05)
    raise AssertionError(label)


def connect():
    connection.clear()
    connection.update(json.loads(run(args + ["desktop"], input='{"action":"connect"}', env=env, timeout=90)))


def api(path, body=None, method=None):
    request = urllib.request.Request(
        connection["url"] + "/v1" + path, data=None if body is None else json.dumps(body).encode(),
        headers={"Authorization": "Bearer " + connection["token"], "Content-Type": "application/json"},
        method=method or ("GET" if body is None else "POST"))
    try:
        with urllib.request.urlopen(request, timeout=60) as response:
            raw = response.read()
            return json.loads(raw) if raw else None
    except urllib.error.HTTPError as error:
        return {"http": error.code, "error": error.read().decode()}


def chat():
    return api("/threads", {"provider": "echo", "model": "echo-1"})["id"]


def call(thread, name, arguments, timeout=60):
    """Run one tool call in a turn of its own, and return its recorded result."""
    text = f"!tool {name} " + (arguments if isinstance(arguments, str) else json.dumps(arguments))
    started = api(f"/threads/{thread}/turns", {"requestId": str(uuid.uuid4()), "text": text})
    assert "id" in started, started
    until(lambda: api(f"/turns/{started['id']}")["status"] not in ("queued", "running"),
          f"the {name} call did not finish", timeout)
    results = [item["data"] for item in api(f"/threads/{thread}/items")
               if item["data"]["type"] == "tool_result" and item["turnId"] == started["id"]]
    assert results, f"the {name} call has no result"
    return results[-1]


def ok(message):
    global passed
    passed += 1
    print("PASS " + message, flush=True)


try:
    connect()

    # output
    thread = chat()
    started = call(thread, "bash", {"command": "printf 'Listening on (http://0.0.0.0:3000)\\n'; sleep 1; "
                                               "printf 'boom\\n'; exit 3", "run_in_background": True})
    command_id = started["metadata"]["command"]["id"]
    matched = call(thread, "bash_output", {"id": command_id, "wait_seconds": 30, "until": "match",
                                           "pattern": "Listening on (http"})
    assert not matched["is_error"] and "Listening on (http://0.0.0.0:3000)" in matched["output"], matched
    waited = call(thread, "bash_output", {"bash_id": command_id, "wait_seconds": 900})
    assert not waited["is_error"], waited
    assert "boom" in waited["output"] and "3" in waited["output"], waited
    again = call(thread, "bash_output", {"id": command_id, "tail_lines": 5000})
    assert not again["is_error"], again
    ok("bash_output reads a command that exited non-zero, with a long wait, a plain-text pattern and bash_id")

    # record
    subprocess.run(args + ["serve", "--stop"], env=env, capture_output=True, timeout=60)
    connect()
    recorded = call(thread, "bash_output", {"id": command_id})
    assert not recorded["is_error"], recorded
    assert recorded["output"].startswith(f"Command {command_id} `printf") and "exited with code 3" in recorded["output"], \
        recorded
    assert "boom" in recorded["output"], recorded
    stopped = call(thread, "bash_stop", {"id": command_id})
    assert not stopped["is_error"] and "had already ended" in stopped["output"], stopped
    unknown = call(thread, "bash_output", {"id": "cmd_missing"})
    assert unknown["is_error"] and "There is no command cmd_missing in this chat" in unknown["output"], unknown
    ok("after a restart a command no longer followed is answered from the chat's record")

    # patch
    thread = chat()
    (workspace / "steps.py").write_text(
        "def start():\n    if ready:\n        go()\n    return\n\n"
        "def stop():\n    if ready:\n        go()\n    return\n")
    patched = call(thread, "apply_patch", {"input": (
        "*** Begin Patch\n*** Update File: steps.py\n"
        "@@ def start():\n     if ready:\n-        go()\n+        begin()\n"
        "@@\n     if ready:\n-        go()\n+        end()\n"
        "*** End Patch\n")})
    assert not patched["is_error"], patched
    assert (workspace / "steps.py").read_text() == (
        "def start():\n    if ready:\n        begin()\n    return\n\n"
        "def stop():\n    if ready:\n        end()\n    return\n"), (workspace / "steps.py").read_text()
    refused = call(thread, "apply_patch", {"input": (
        "*** Begin Patch\n*** Update File: steps.py\n@@\n     return\n+    # done\n*** End Patch\n")})
    assert refused["is_error"] and "ambiguous (2 matches, at lines 4, 9)" in refused["output"], refused
    ok("apply_patch follows the cursor through repeated context, and says which lines a placeless hunk could mean")

    # locators
    thread = chat()
    classes = ("class FooBar:\n    def run(self):\n        return 1\n\n"
               "class Foo:\n    def run(self):\n        return 1\n")
    (workspace / "shapes.py").write_text(classes)
    named = call(thread, "apply_patch", {"input": (
        "*** Begin Patch\n*** Update File: shapes.py\n"
        "@@ class Foo\n-        return 1\n+        return 2\n*** End Patch\n")})
    assert not named["is_error"], named
    assert (workspace / "shapes.py").read_text() == classes[:classes.rindex("return 1")] + "return 2\n", \
        (workspace / "shapes.py").read_text()
    (workspace / "shapes.py").write_text(
        "# TODO: handle(): see parse\n    return None\ndef handle():\n    return None\n")
    part = call(thread, "apply_patch", {"input": (
        "*** Begin Patch\n*** Update File: shapes.py\n"
        "@@ handle()\n-    return None\n+    return 1\n*** End Patch\n")})
    assert part["is_error"] and "ambiguous (2 matches, at lines 2, 4)" in part["output"], part
    assert "is part of lines 1, 3" in part["output"], part
    (workspace / "runs.py").write_text(
        "def start():\n    go()\n\ndef stop():\n    go()\n\ndef restart():\n    go()\n")
    misspelt = call(thread, "apply_patch", {"input": (
        "*** Begin Patch\n*** Update File: runs.py\n"
        "@@ def start():\n-    go()\n+    begin()\n"
        "@@ def restrat():\n-    go()\n+    again()\n*** End Patch\n")})
    assert misspelt["is_error"] and "is no line of the file" in misspelt["output"], misspelt
    assert (workspace / "runs.py").read_text().count("go()") == 3, (workspace / "runs.py").read_text()
    ok("apply_patch locators name whole names, and a locator that names no line steers no hunk")

    # passed locators
    thread = chat()
    runs = "def start():\n    go()\n\ndef stop():\n    go()\n\ndef restart():\n    go()\n"
    begin = "@@ def start():\n-    go()\n+    begin()\n"

    def patch(name, hunks):
        return call(thread, "apply_patch", {"input": (
            f"*** Begin Patch\n*** Update File: {name}\n{hunks}*** End Patch\n")})

    def refused(name, text, hunks, says):
        (workspace / name).write_text(text)
        result = patch(name, hunks)
        assert result["is_error"] and says in result["output"], result
        assert (workspace / name).read_text() == text, (workspace / name).read_text()

    refused("runs.py", runs, begin + "@@ def start():\n-    go()\n+    again()\n",
            "names line 1, which the hunks before it have passed, and none of them is in the block it opens")
    refused("runs.py", runs.replace("    go()\n\ndef restart", "    go()\n    done()\n\ndef restart") + "    done()\n",
            begin + "@@ def start():\n     go()\n+    again()\n", "which the hunks before it have passed")
    refused("runs.py", "# start here: the entry point\n" + runs,
            begin + "@@ start here\n-    go()\n+    again()\n",
            "\"start here\" names line 1, which the hunks before it have passed")
    refused("runs.py", "# run it once\n# run it twice\n" + runs,
            begin + "@@ run it\n-    go()\n+    again()\n", "\"run it\" is part of lines 1, 2")
    refused("ab.py", "def a():\n    go()\ndef b():\n    pass\n", "@@ def b():\n-    go()\n+    stop()\n",
            "is not after the line its @@ line \"def b():\" names (line 3): \"    go()\" is at line 2, above it")
    refused("foo.py", "class FooBar:\n    x = 1\nclass Baz:\n    x = 1\n", "@@ class Foo\n-    x = 1\n+    x = 2\n",
            "\"class Foo\" is part of line 1, and does not name it")
    mixed = "\tfunction start() {\n\t\tgo();\n    }\n    function stop() {\n        go();\n    }\n" \
            "    function restart() {\n        go();\n    }\n"
    refused("runs.js", mixed, "@@ function start() {\n-\t\tgo();\n+\t\tbegin();\n"
            "@@ function start() {\n-        go();\n+        again();\n", "none of them is in the block it opens")
    (workspace / "runs.py").write_text("def start():\n    go()\n\n    go()\n\ndef stop():\n    go()\n")
    second = patch("runs.py", begin + "@@ def start():\n-    go()\n+    again()\n")
    assert not second["is_error"], second
    assert (workspace / "runs.py").read_text() == \
        "def start():\n    begin()\n\n    again()\n\ndef stop():\n    go()\n", (workspace / "runs.py").read_text()
    (workspace / "ab.py").write_text("def a():\n    go()\n\n@cache\ndef b():\n    pass\n")
    decorated = patch("ab.py", "@@ def b():\n-@cache\n+@lru_cache\n def b():\n")
    assert not decorated["is_error"], decorated
    assert (workspace / "ab.py").read_text() == "def a():\n    go()\n\n@lru_cache\ndef b():\n    pass\n", \
        (workspace / "ab.py").read_text()
    ok("apply_patch takes a passed locator only inside its block, and a named line only from where a hunk reaches it")

    # indentation
    thread = chat()
    nested = "def f():\n    if x:\n        a()\n        b()\n"
    (workspace / "nested.py").write_text(nested)
    uneven = call(thread, "apply_patch", {"input": (
        "*** Begin Patch\n*** Update File: nested.py\n"
        "@@\n   if x:\n     a()\n-    b()\n+    c()\n*** End Patch\n")})
    assert uneven["is_error"] and "with other indentation" in uneven["output"], uneven
    assert (workspace / "nested.py").read_text() == nested, (workspace / "nested.py").read_text()
    ok("apply_patch refuses to add lines where the hunk's indentation differs unevenly from the file's")

    # edit
    thread = chat()
    (workspace / "server.py").write_text("class Server:\n    def run(self):\n        self.listen()\n        self.serve()\n")
    edited = call(thread, "edit", {"path": "server.py", "old": "def run(self):\n    self.listen()",
                                   "new": "def run(self):\n    self.bind()\n    self.listen()"})
    assert not edited["is_error"] and "it was found" in edited["output"], edited
    assert (workspace / "server.py").read_text() == (
        "class Server:\n    def run(self):\n        self.bind()\n        self.listen()\n        self.serve()\n"), \
        (workspace / "server.py").read_text()
    (workspace / "calls.py").write_text("x = foo()\n")
    inline = call(thread, "edit", {"path": "calls.py", "old": "\n    foo()\n", "new": "\n    bar()\n"})
    assert inline["is_error"], inline
    assert (workspace / "calls.py").read_text() == "x = foo()\n", (workspace / "calls.py").read_text()
    ok("an edit written with other indentation is made in the one place it means, indented as the file is")

    # wrapper
    thread = chat()
    (workspace / "note.txt").write_text("hello\n")
    wrapped = call(thread, "read", {"name": "read", "arguments": json.dumps({"path": "note.txt"})})
    assert not wrapped["is_error"] and "hello" in wrapped["output"], wrapped
    other = call(thread, "read", {"function": "bash", "arguments": {"command": "ls"}})
    assert other["is_error"] and "Call bash itself" in other["output"], other
    ok("a call written inside a tool's arguments runs as the call it holds")
finally:
    if connection:
        subprocess.run(args + ["serve", "--stop"], env=env, capture_output=True, timeout=60)
    print(f"{passed} passed", flush=True)
    e2e_scratch.settle(root)
