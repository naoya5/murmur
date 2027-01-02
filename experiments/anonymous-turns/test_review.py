import array
import base64
import io
import unittest
import wave

from lab import FRAME, ZERO
from review import baseline, cues, wav_data
from review_fixtures import fixtures
from switch_review import MAX_GAP, MIN_GAP, WINDOW, BoundaryProbe, compare, stable


class Review(unittest.TestCase):
    @classmethod
    def setUpClass(cls):
        cls.cases = fixtures()

    def test_controlled_positives_with_unavoidable_false_cues(self):
        a, b = (self.cases[n] for n in ("different-voices", "one-variable-voice"))
        self.assertIs(a[0], b[0])
        found = cues(a[0])[0]
        self.assertEqual(found, [(25, 1), (48, 1)])
        self.assertEqual(compare(a[1], found), dict(matched=2, false_cues=0, missed=0))
        self.assertEqual(compare(b[1], found), dict(matched=0, false_cues=2, missed=0))

    def test_pitch_only_changes_not_assigned_people(self):
        rows, truth = self.cases["intonation"]
        self.assertEqual(compare(truth, baseline(rows))["false_cues"], 2)
        self.assertEqual(cues(rows)[0], [])

    def test_known_limits_counted_as_missed_never_success(self):
        for case, missed in (("identical-pitches", 1), ("rapid", 27), ("overlap", 1)):
            rows, truth = self.cases[case]
            self.assertEqual(compare(truth, cues(rows)[0]),
                             dict(matched=0, false_cues=0, missed=missed))

    def test_silence_is_bounded_and_no_state_leaks_across_inputs(self):
        rows, _ = self.cases["different-voices"]
        def count(gap):
            pairs = rows[2:20] + [(ZERO, ZERO)] * gap + rows[25:43]
            return cues(pairs)[0]
        self.assertEqual(count(MIN_GAP-1), [])
        self.assertEqual(len(count(MIN_GAP)), 1)
        self.assertEqual(len(count(MAX_GAP)), 1)
        self.assertEqual(count(MAX_GAP+1), [])
        self.assertEqual(cues(rows[2:20] + rows[20:25] + [(b,a) for a,b in rows[25:43]])[0], [])
        self.assertEqual(cues(rows[25:43])[0], [])

    def test_candidate_timestamp_and_visibility_latency_are_distinct(self):
        rows, _ = self.cases["different-voices"]
        det = BoundaryProbe()
        observed = [(i, v) for i, (_, pcm) in enumerate(rows) for v in [det.push(pcm)] if v is not None]
        self.assertEqual(observed, [(25+WINDOW-1, 25), (48+WINDOW-1, 48)])

    def test_insufficient_voicing_unstable_centers_and_dc_abstain(self):
        steady = (7., 1.)
        self.assertIsNone(stable([steady]*5+[None]*3))
        self.assertIsNone(stable([(6., 1.), (8., 3.)]*4))
        d = BoundaryProbe()
        for _ in range(100):
            self.assertIsNone(d.push(array.array("h", [500])*FRAME))
        self.assertEqual(len(d.tail), WINDOW)

    def test_same_source_only_one_to_one_matching_and_tolerance(self):
        self.assertEqual(compare([(4,1),(10,1),(10,0)], [(2,1),(2,1),(13,1),(8,0)]),
                         dict(matched=2, false_cues=2, missed=1))

    def test_replay_wav_is_stereo_fixture_only(self):
        pair = (array.array("h",[12])*FRAME, array.array("h",[-14])*FRAME)
        with wave.open(io.BytesIO(base64.b64decode(wav_data([pair])))) as f:
            self.assertEqual((f.getframerate(),f.getnchannels(),f.getnframes()), (16000,2,FRAME))
            self.assertEqual(f.readframes(1), b'\x0c\x00\xf2\xff')

if __name__ == "__main__":
    unittest.main()
