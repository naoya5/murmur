"""Review-only switch cues for fixed synthetic fixtures; never accepts an audio path."""
import argparse
import array
import base64
import io
import json
import math
from pathlib import Path
import statistics
import sys
import time
import wave

from lab import RATE, Stream
from review_fixtures import fixtures
from switch_review import BoundaryProbe, compare


def cues(rows):
    detectors = [BoundaryProbe(), BoundaryProbe()]
    events, times = [], []
    for pair in rows:
        start = time.perf_counter_ns()
        for ch, (det, pcm) in enumerate(zip(detectors, pair)):
            onset = det.push(pcm)
            if onset is not None:
                events.append((onset, ch))
        times.append(time.perf_counter_ns() - start)
    return events, times


def baseline(rows):
    # Convert the old anonymous-label probe into boundary events. Keep the
    # last known label across abstentions rather than calling each silence a
    # new person. Raw speaker-time scores remain independently available.
    stream, last, out = Stream(), [None, None], []
    for tick, pcm in enumerate(rows):
        _, mask = stream.push(pcm)
        for ch in (0, 1):
            track = (mask >> (2 * ch)) & 3
            if track:
                if last[ch] is not None and last[ch] != track:
                    out.append((tick, ch))
                last[ch] = track
    return out


def wav_data(rows):
    # Stereo: left = mic fixture, right = Mac fixture. No user audio source.
    merged = array.array("h")
    for a, b in rows:
        for x, y in zip(a, b):
            merged.extend((x, y))
    if sys.byteorder != "little":
        merged.byteswap()
    buf = io.BytesIO()
    with wave.open(buf, "wb") as out:
        out.setparams((2, 2, RATE, 0, "NONE", "not compressed"))
        out.writeframes(merged.tobytes())
    return base64.b64encode(buf.getvalue()).decode("ascii")


def report(system=False, html=False):
    timings, results, cards = [], {}, []
    bank = fixtures(system)
    # Put speech first when present so manual QA can start by listening to words.
    for name in sorted(bank, key=lambda n: not n.startswith("ja-")):
        rows, truth = bank[name]
        proposed, _ = cues(rows)
        old = baseline(rows)
        results[name] = {k: compare(truth, v) for k, v in
                         (("no_cues", []), ("pitch_only", old), ("review", proposed))}
        if html:
            cards.append(dict(name=name, frames=len(rows), proposals=proposed,
                              reference=truth, audio=wav_data(rows)))
        else:
            for _ in range(3):
                timings.extend(cues(rows)[1])
    if html:
        source = Path(__file__).with_name("review_template.html").read_text(encoding="utf8")
        # JSON fields are fixed synthetic fixture names, integers and Base64.
        return source.replace("/* FIXED_FIXTURES */[]", json.dumps(cards).replace("<", "\\u003c"))
    return dict(per_case=results, window_ms=320, tolerance_ms=80,
                warm_frame_pair_us_p50=round(statistics.median(timings) / 1000, 1),
                warm_frame_pair_us_p95=round(sorted(timings)[math.ceil(len(timings)*.95)-1] / 1000, 1))


if __name__ == "__main__":
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--system-speech", action="store_true", help="also use two installed Japanese voices")
    parser.add_argument("--html", action="store_true", help="emit a standalone synthetic-only manual QA page")
    args = parser.parse_args()
    result = report(args.system_speech, args.html)
    print(result if args.html else json.dumps(result, indent=2))
