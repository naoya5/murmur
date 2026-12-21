"""Verify response framing and fail-closed paths without a model or microphone."""
import json
import subprocess
import sys

requests = b"\n".join((
    b'{"op":"reset"}',
    b'{"op":"transcribe","pcm":"AAAAAA=="}',
    b'{"op":"load","model":"relative"}',
    b'{"op":"load","model":"/dev/null","computeUnits":"cpuOnly"}',
    b"x" * 5_200_001,
    b'{ broken',
    b'{"op":"reset"}',
    b""
))
result = subprocess.run([sys.argv[1]], input=requests, capture_output=True, check=True, timeout=10)
replies = [json.loads(line) for line in result.stdout.splitlines()]
assert replies == [
    {"ok": True},
    {"ok": False, "error": "state"},
    {"ok": False, "error": "state"},
    {"ok": False, "error": "engine"},
    {"ok": False, "error": "invalid"},
    {"ok": False, "error": "invalid"},
    {"ok": True},
], replies
assert b"/dev/null" not in result.stderr
print("Core ML bridge smoke passed")

# Do not close stdin before waiting: persistent request/reply must not buffer
# short requests until the end of the pipe.
import select
with subprocess.Popen([sys.argv[1]], stdin=subprocess.PIPE, stdout=subprocess.PIPE) as child:
    try:
        child.stdin.write(b'{"op":"reset"}\n')
        child.stdin.flush()
        readable, _, _ = select.select([child.stdout], [], [], 3)
        assert readable, "child buffered a complete request on an open pipe"
        assert json.loads(child.stdout.readline()) == {"ok": True}
    finally:
        child.terminate()
        child.wait(timeout=3)
print("Persistent request/reply passed")
