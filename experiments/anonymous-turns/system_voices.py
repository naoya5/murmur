"""Optional fixed-text macOS synthesis. No arbitrary input, user audio or microphone."""
import array
import os
import pathlib
import subprocess
import sys
import tempfile
import wave

# Keep imports in this direction: the default deterministic gate never needs say.
from lab import FRAME, RATE, ZERO, active


def fixed_clips(review=False):
    if sys.platform != "darwin":
        raise ValueError("the optional system-speech fixture needs macOS")
    with tempfile.TemporaryDirectory(prefix="murmur-synthetic-turns-") as tmp:
        directory = pathlib.Path(tmp)
        phrases = [
            ("Kyoko", "録音を始めます。"),
            ("Otoya", "資料を確認します。"),
        ]
        listing = subprocess.run(["/usr/bin/say", "-v", "?"], capture_output=True,
                                 check=True, timeout=20, text=True).stdout
        # Otoya is not included on all systems. Select an *already listed*
        # Japanese system voice instead, without installing one.
        names = [line.split("ja_JP")[0].strip() for line in listing.splitlines() if "ja_JP" in line]
        if "Kyoko" not in names or len(set(names)) < 2:
            raise ValueError("two installed Japanese voices including Kyoko are required")
        if "Otoya" not in names:
            phrases[1] = (next(n for n in names if n != "Kyoko"), phrases[1][1])
        if review:
            a, b = phrases
            phrases = [a, (a[0], b[1]), (b[0], a[1]), b]
        clips = []
        for n, (voice, text) in enumerate(phrases):
            dest = directory / f"synthetic-{n}.wav"
            subprocess.run(["/usr/bin/say", "-v", voice, "-o", os.fspath(dest),
                            "--file-format=WAVE", "--data-format=LEI16@16000", text],
                           check=True, timeout=30)
            with wave.open(os.fspath(dest), "rb") as w:
                if (w.getframerate(), w.getsampwidth(), w.getnchannels()) != (RATE, 2, 1):
                    raise ValueError("unexpected speech fixture format")
                if not 0 < w.getnframes() <= 10 * RATE:
                    raise ValueError("unexpected speech fixture duration")
                pcm = array.array("h")
                pcm.frombytes(w.readframes(w.getnframes()))
                if sys.byteorder != "little":
                    pcm.byteswap()
                pcm.extend([0] * (-len(pcm) % FRAME))
                clips.append([pcm[i:i + FRAME] for i in range(0, len(pcm), FRAME)])
        return clips


def generated_meeting():
    clips = fixed_clips()
    # Known isolated stems, with one same-source overlap. No listening or
    # ASR. Energy-gated clean stems are a proxy, NOT human turn annotation.
    starts = [2, 2 + len(clips[0]) - min(8, len(clips[0]), len(clips[1]))]
    rows = []
    for tick in range(max(s + len(c) for s, c in zip(starts, clips)) + 2):
        stems = [c[tick-s] if 0 <= tick-s < len(c) else ZERO for s, c in zip(starts, clips)]
        ref = sum(1 << n for n, f in enumerate(stems) if active(f))
        mix = array.array("h", (max(-32768, min(32767, a + b)) for a, b in zip(*stems)))
        rows.append(((ZERO, mix), ref))
    return rows
