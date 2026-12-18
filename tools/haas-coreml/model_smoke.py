"""Run real inference on an explicitly provided synthetic PCM float32le fixture."""
import base64
import json
from pathlib import Path
import subprocess
import sys

binary, bundle, fixture = sys.argv[1:]
raw = Path(fixture).read_bytes()
assert 64_000 <= len(raw) <= 64_000 * 15

def pack(data):
    return base64.b64encode(data).decode("ascii")

def req(op, **options):
    return json.dumps(dict(op=op, **options), ensure_ascii=False)

requests = [
    req("load", model=str(Path(bundle).resolve()), computeUnits="cpuAndGPU"),
    req("transcribe", mode="verbatim", pcm=pack(raw)),
    req("transcribe", mode="intended", pcm=pack(raw)),
    req("enroll", pcm=pack(raw)),
    req("start", method="stream", chunk=2, right=8, mode="intended"),
    *[req("push", pcm=pack(raw[i:i + 64_000])) for i in range(0, len(raw), 64_000)],
    req("finish"),
    req("start", method="draft", mode="verbatim"),
    req("push", pcm=pack(raw[:64_000])),
    req("finish"),
    req("reset"),
]
run = subprocess.run([binary], input=("\n".join(requests) + "\n").encode(),
                     capture_output=True, check=True, timeout=180)
replies = [json.loads(line) for line in run.stdout.splitlines()]
assert len(replies) == len(requests)
for request, reply in zip(requests, replies):
    assert reply["ok"], (json.loads(request)["op"], reply.get("error"))
assert set(replies[0]["modes"]) == {"verbatim", "intended"}
assert replies[0]["streaming"] and replies[0]["enrollment"] and replies[0]["vocabulary"]
assert replies[1]["text"] and replies[2]["text"]
assert len(replies[3]["voiceprint"]) == 192
assert abs(sum(x*x for x in replies[3]["voiceprint"]) - 1) < 0.001
stream = replies[-5]["text"]
assert stream
print("verbatim:", replies[1]["text"])
print("intended:", replies[2]["text"])
print("stream:", stream)
print("enrollment: synthesized fixture, 192 normalized floats (not stored)")
