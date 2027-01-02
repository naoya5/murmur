"""Fixed fixture bank. Acoustic estimators never receive the authored reference."""
import array
import math
from lab import CASES, FRAME, RATE, ZERO, synthetic


def boundaries(spans):
    # Reference is a NEW speaker onset on an already used capture source,
    # including an entrant during overlap. A second capture source isn't a
    # switch. Do not create an event for a repeated speaker or for noise.
    last = [None, None]
    output = []
    for start, _, ch, who, *_ in sorted(spans):
        if who is not None:
            if last[ch] is not None and last[ch] != who:
                output.append((start, ch))
            last[ch] = who
    return output


def same_pcm_pair():
    # The SAME signal must produce the same cue, even with opposing human
    # references. This is an identifiability control, not merely a noisy case.
    blocks = [(2, 20, 132, .10), (25, 43, 229, .72), (48, 66, 133, .10)]
    rows = []
    for i in range(68):
        f = ZERO
        for start, end, hz, harmonic in blocks:
            if start <= i < end:
                f = array.array("h")
                for n in range(FRAME):
                    phase = math.tau * hz * (i * FRAME + n) / RATE
                    f.append(round(3200 * (math.sin(phase) + harmonic * math.sin(3 * phase))))
        rows.append((ZERO, f))
    return rows


def fixtures(system=False):
    out = {name: ([pcm for pcm, _ in synthetic(spans)], boundaries(spans))
           for name, spans in CASES.items()}
    rows = same_pcm_pair()
    out["different-voices"] = rows, [(25, 1), (48, 1)]
    out["one-variable-voice"] = rows, []
    # Two deliberately indistinguishable synthetic voices, separated by a
    # valid pause, so detector abstention is still charged as a missed switch.
    spans = [(2, 20, 1, 0, 150, 1), (25, 43, 1, 1, 150, 1)]
    out["identical-pitches"] = [pcm for pcm, _ in synthetic(spans)], boundaries(spans)
    if system:
        from system_voices import fixed_clips
        from lab import active
        clips = fixed_clips(review=True)
        for name, (left, right) in {
            "ja-same-voice-new-phrase": (0, 1),
            "ja-new-voice-same-phrase": (0, 2),
            "ja-new-voice-new-phrase": (0, 3),
        }.items():
            first, second = clips[left], clips[right]
            audio = [ZERO] * 2 + first + [ZERO] * 7
            onset = len(audio) + next(i for i, f in enumerate(second) if active(f))
            out[name] = ([(ZERO, f) for f in audio + second + [ZERO] * 2],
                         [] if right == 1 else [(onset, 1)])
    return out
