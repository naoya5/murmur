"""Synthetic-only diarization feasibility lab. Not imported or bundled by Murmur."""
import argparse
import array
import itertools
import json
import math
import statistics
import sys
import time
import tracemalloc

RATE = 16_000
FRAME = 640  # 40 ms, no lookahead
ZERO = array.array("h", [0]) * FRAME
GATE = 200  # signed 16-bit RMS
COUNT = tuple(bin(i).count("1") for i in range(16))


def active(frame):
    return sum(x * x for x in frame) >= GATE * GATE * FRAME


def pitch(frame):
    # Meeting-local periodicity estimate, not a speaker embedding or enrolled voice.
    raw = [sum(frame[i:i + 4]) / 4 for i in range(0, FRAME, 4)]
    mean = sum(raw) / len(raw)
    y = [s - mean for s in raw]
    # Normalized autocorrelation: skip unreliable/unvoiced frames, prefer the
    # first strong local maximum so multiples of the period do not win.
    scores = []
    for lag in range(11, 52):
        a, b = y[:-lag], y[lag:]
        dot = sum(i * j for i, j in zip(a, b))
        norm = math.sqrt(sum(i * i for i in a) * sum(j * j for j in b))
        scores.append(dot / norm if norm else 0.)
    threshold = max(.68, .9 * max(scores))
    for k in range(1, len(scores) - 1):
        if scores[k] >= threshold and scores[k - 1] < scores[k] >= scores[k + 1]:
            return 4000 / (k + 11)
    return None


def band(frame):
    hz = pitch(frame)
    return int(hz >= 170) if hz is not None else None


class Stream:
    """Two channels; each has at most two anonymous, meeting-local labels."""
    def __init__(self):
        self.last = [None, None]
        self.pending = [0, 0]

    def push(self, channels):
        source = candidate = 0
        for ch, frame in enumerate(channels):
            if not active(frame):
                self.last[ch], self.pending[ch] = None, 0
                continue
            source |= 1 << (2 * ch)
            new = band(frame)
            if new is None:
                self.pending[ch] = 0
                continue  # Abstentions count as misses, never as correct labels.
            if self.last[ch] is None or new == self.last[ch]:
                self.last[ch], self.pending[ch] = new, 0
            else:
                self.pending[ch] += 1
                if self.pending[ch] >= 3:
                    self.last[ch], self.pending[ch] = new, 0
            candidate |= 1 << (2 * ch + self.last[ch])
        return source, candidate


# (start frame, end frame, source, anonymous reference speaker, Hz, gain).
# The reference is authored independently of the estimator. Each case is a
# separate meeting; no mapping or state crosses cases.
CASES = {
    "separated": [(2, 17, 1, 0, 126, 1), (19, 34, 1, 1, 226, 1),
                  (36, 51, 1, 0, 126, 1), (53, 68, 1, 1, 226, 1)],
    "similar": [(2, 17, 1, 0, 126, 1), (19, 34, 1, 1, 141, 1),
                (36, 51, 1, 0, 126, 1), (53, 68, 1, 1, 141, 1)],
    "intonation": [(2, 22, 1, 0, 125, 1), (22, 42, 1, 0, 210, 1),
                   (42, 62, 1, 0, 125, 1)],
    "rapid": [(2 + 2*i, 4 + 2*i, 1, i % 2, (128, 224)[i % 2], 1)
              for i in range(28)],
    "overlap": [(2, 42, 1, 0, 122, 1), (22, 62, 1, 1, 223, .7)],
    "two-sources": [(2, 42, 0, 0, 127, 1), (22, 62, 1, 1, 128, 1)],
    "non-speech": [(2, 22, 1, 0, 128, 1), (26, 41, 1, None, 224, .8)],
    "quiet": [(2, 22, 1, 0, 215, 1), (23, 43, 1, 1, 136, .02)],
}


def synthetic(events):
    rows = []
    for tick in range(max(e[1] for e in events) + 2):
        channels = [array.array("h", ZERO), array.array("h", ZERO)]
        ref = 0
        for start, end, ch, ident, hz, gain in events:
            if start <= tick < end:
                if ident is not None:
                    ref |= 1 << ident
                for i in range(FRAME):
                    phase = math.tau * hz * (tick * FRAME + i) / RATE
                    channels[ch][i] += round(gain * 3600 * (
                        math.sin(phase) + .3 * math.sin(phase * 2)))
        rows.append((channels, ref))
    return rows


def score(refs, hyps):
    """Permutation-scored speaker-time error. No collar; overlap is included."""
    if len(refs) != len(hyps):
        raise ValueError("length mismatch")
    ref_count = sum(COUNT[r] for r in refs)
    if not ref_count:
        raise ValueError("no reference speaker-time")
    miss = sum(max(0, COUNT[r] - COUNT[h]) for r, h in zip(refs, hyps))
    extra = sum(max(0, COUNT[h] - COUNT[r]) for r, h in zip(refs, hyps))
    # Hypothesis tracks (0..3) get ONE one-to-one mapping for the whole
    # meeting. Unused reference IDs are dummy matches; splits are penalized.
    best = math.inf
    for perm in itertools.permutations(range(4)):
        lookup = [sum(1 << perm[k] for k in range(4) if h & (1 << k)) for h in range(16)]
        conf = sum(min(COUNT[r], COUNT[h]) - COUNT[r & lookup[h]]
                   for r, h in zip(refs, hyps))
        best = min(conf, best)
    return dict(miss=miss, false_alarm=extra, confusion=best, reference=ref_count)


def evaluate(rows):
    stream = Stream()
    ref, baseline, probe, ns = [], [], [], []
    for pcm, r in rows:
        t0 = time.perf_counter_ns()
        a, b = stream.push(pcm)
        ns.append(time.perf_counter_ns() - t0)
        ref.append(r)
        baseline.append(a)
        probe.append(b)
    return dict(reference=ref, source=baseline, probe=probe,
                source_error=score(ref, baseline), probe_error=score(ref, probe)), ns


def report(with_speech=False):
    fixtures = {name: synthetic(spans) for name, spans in CASES.items()}
    if with_speech:
        from system_voices import generated_meeting
        fixtures["system-speech"] = generated_meeting()
    timings, results = [], {}
    for name, rows in fixtures.items():
        result, _ = evaluate(rows)  # one unmeasured warm-up
        results[name] = result
        for _ in range(3):
            _, ns = evaluate(rows)
            timings.extend(ns)
    # Separate from timing. Measures Python allocations made while processing
    # two-active-source frames, not process RSS or fixture data.
    tracemalloc.start()
    stream = Stream()
    for pair, _ in fixtures["two-sources"]:
        stream.push(pair)
    _, peak = tracemalloc.get_traced_memory()
    tracemalloc.stop()
    return dict(frame_ms=40, cases=results,
                frame_pair_wall_us_p50=round(statistics.median(timings) / 1000, 2),
                frame_pair_wall_us_p95=round(sorted(timings)[math.ceil(.95 * len(timings)) - 1] / 1000, 2),
                working_python_peak_bytes=peak)


if __name__ == "__main__":
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--system-speech", action="store_true",
                        help="also generate fixed Japanese speech using installed macOS voices")
    args = parser.parse_args()
    json.dump(report(args.system_speech), sys.stdout, separators=(",", ":"))
    print()
