import array
import unittest

from lab import CASES, FRAME, ZERO, Stream, evaluate, score, synthetic


class Scoring(unittest.TestCase):
    def test_global_mapping_is_invariant_to_anonymous_names(self):
        self.assertEqual(score([1, 2, 3], [8, 4, 12]),
                         dict(reference=4, confusion=0, miss=0, false_alarm=0))

    def test_cannot_rename_per_turn_or_reuse_reference_labels(self):
        self.assertEqual(score([1, 1, 1], [1, 4, 2])["confusion"], 2)

    def test_overlap_is_speaker_time_and_silence_can_have_false_alarm(self):
        self.assertEqual(score([3, 0, 1], [1, 1, 1]),
                         dict(reference=3, confusion=0, miss=1, false_alarm=1))

    def test_zero_reference_and_length_mismatch_are_not_perfect(self):
        for refs, hyps in (([0], [1]), ([1], [])):
            with self.assertRaises(ValueError):
                score(refs, hyps)


class Probe(unittest.TestCase):
    @classmethod
    def setUpClass(cls):
        cls.r = {k: evaluate(synthetic(v))[0] for k, v in CASES.items()}

    def test_silence_and_nonperiodic_offset_abstain(self):
        s = Stream()
        self.assertEqual(s.push([ZERO, ZERO]), (0, 0))
        self.assertEqual(s.push([ZERO, array.array("h", [300]) * FRAME]), (4, 0))

    def test_two_tones_separated_but_nearby_tones_not_distinguished(self):
        self.assertEqual(self.r["separated"]["probe_error"]["confusion"], 0)
        self.assertEqual(self.r["similar"]["probe_error"]["confusion"], 30)

    def test_one_person_two_bands_is_false_split(self):
        row = self.r["intonation"]
        self.assertEqual(row["source_error"]["confusion"], 0)
        self.assertEqual(row["probe_error"]["confusion"], 20)

    def test_rapid_turns_missed_by_debounce(self):
        self.assertEqual(self.r["rapid"]["probe_error"]["confusion"], 28)

    def test_same_channel_overlap_never_fabricates_two_people(self):
        self.assertEqual(self.r["overlap"]["probe_error"]["miss"], 20)

    def test_two_sources_can_be_active_without_attributing_identities(self):
        self.assertEqual(self.r["two-sources"]["probe_error"],
                         dict(reference=80, confusion=0, miss=0, false_alarm=0))

    def test_quiet_speech_and_periodic_noise_have_a_cost(self):
        self.assertEqual(self.r["quiet"]["probe_error"]["miss"], 20)
        self.assertEqual(self.r["non-speech"]["probe_error"]["false_alarm"], 15)


if __name__ == "__main__":
    unittest.main()
