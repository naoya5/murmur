"""Unbundled, abstaining acoustic-change reviewer. A cue is not a speaker label."""
from collections import deque
import math
from statistics import median

from lab import RATE, active, pitch

WINDOW = 8  # 320 ms on each side; availability is WINDOW frames AFTER onset
MIN_GAP, MAX_GAP = 3, 50  # 120 ms .. 2 seconds


def observation(pcm):
    hz = pitch(pcm)
    if hz is None:
        return None
    mean = sum(pcm) / len(pcm)
    energy = sum((x - mean) ** 2 for x in pcm)
    if energy == 0:
        return None
    # RMS of the first difference relative to the fundamental's response.
    # This describes high harmonics; changes in vowels or microphone position
    # ALSO change it. Never interpret either measure as a voiceprint.
    delta = sum((b - a) ** 2 for a, b in zip(pcm, pcm[1:]))
    shape = math.sqrt(delta / energy) / (2 * math.sin(math.pi * hz / RATE))
    return math.log2(hz), shape


def stable(samples):
    voiced = [s for s in samples if s is not None]
    if len(samples) != WINDOW or len(voiced) < 6:
        return None
    a, b = zip(*voiced)
    center = median(a), median(b)
    if median(abs(x - center[0]) for x in a) > .10 or median(abs(x - center[1]) for x in b) > .12:
        return None
    return center


class BoundaryProbe:
    """One capture source, one meeting, fixed RAM. Emits only a frame index."""
    def __init__(self):
        self.tail = deque(maxlen=WINDOW)
        self.gap = 0
        self.pending = None
        self.left = None
        self.tick = -1

    def push(self, pcm):
        self.tick += 1
        if not active(pcm):
            if self.gap == 0:
                self.left = stable(self.tail)
                self.tail.clear()
            self.gap = min(MAX_GAP + 1, self.gap + 1)
            if self.gap > MAX_GAP:
                self.left = None
            self.pending = None
            return None

        if self.gap:
            if MIN_GAP <= self.gap <= MAX_GAP and self.left is not None:
                self.pending = (self.tick, self.left)
            self.left, self.gap = None, 0
        self.tail.append(observation(pcm))
        if self.pending is None or len(self.tail) < WINDOW:
            return None
        onset, before = self.pending
        self.pending = None
        after = stable(self.tail)
        if (after is not None and abs(after[0] - before[0]) >= .45
                and abs(after[1] - before[1]) >= .24):
            return onset
        return None


def compare(truth, proposed, tolerance=2):
    """One-to-one chronological match, per capture source, ±80 ms by default."""
    hit = missed = extra = 0
    for ch in (0, 1):
        a = sorted(t for t, c in truth if c == ch)
        b = sorted(t for t, c in proposed if c == ch)
        i = j = 0
        while i < len(a) and j < len(b):
            if b[j] < a[i] - tolerance:
                extra += 1
                j += 1
            elif a[i] < b[j] - tolerance:
                missed += 1
                i += 1
            else:
                hit += 1
                i += 1
                j += 1
        missed += len(a) - i
        extra += len(b) - j
    return dict(matched=hit, false_cues=extra, missed=missed)
