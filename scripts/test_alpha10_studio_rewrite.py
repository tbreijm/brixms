"""Focused tests for the opt-in ordinal-prejoin Studio rewrite."""

from pathlib import Path
import tempfile
import unittest

from scripts.alpha10_studio_rewrite import (
    rewrite_factor_pair_witnesses,
    rewrite_ordinal_prejoin,
    rewrite_compact_storage,
)


ORIGINAL = """rel derived progressions_heard = select { song: t.song, signature: p.signature, sections: count() }
  from p in content::progressions, b in believed, t in identity::selected_takes
  where p.run == b.run && b.recording == t.id group by t.song, p.signature
// Each unordered pair once: BrixMS cannot order strings, so the songs' ordinals decide.
rel derived shared_progressions = select { a: x.song, b: y.song, signature: x.signature }
  from x in progressions_heard, y in progressions_heard, sa in identity::songs, sb in identity::songs
  where x.signature == y.signature && sa.id == x.song && sb.id == y.song && sa.ordinal < sb.ordinal
rel derived motif_via = select { song: p.b, motif: u.motif, via: p.a }
"""


class OrdinalPrejoinRewriteTests(unittest.TestCase):
    def test_rewrites_only_the_shared_progression_join(self):
        with tempfile.TemporaryDirectory(prefix="a10-ordinal-prejoin-") as tmp:
            fixture = Path(tmp)
            (fixture / "brix").mkdir()
            music = fixture / "brix/music.brix"
            music.write_text(ORIGINAL)

            rewrite_ordinal_prejoin(fixture)

            rewritten = music.read_text()
            self.assertIn(
                "rel derived progressions_heard = select { song: t.song, signature: p.signature, sections: count() }",
                rewritten,
            )
            self.assertIn(
                "rel derived progressions_heard_ordered = select { song: p.song, signature: p.signature, sections: p.sections, ordinal: s.ordinal }",
                rewritten,
            )
            self.assertIn("from p in progressions_heard, s in identity::songs where s.id == p.song", rewritten)
            self.assertIn("from x in progressions_heard_ordered, y in progressions_heard_ordered", rewritten)
            self.assertIn("where x.signature == y.signature && x.ordinal < y.ordinal", rewritten)
            self.assertIn("rel derived shared_progressions = select { a: x.song, b: y.song, signature: x.signature }", rewritten)
            self.assertIn("rel derived motif_via = select { song: p.b, motif: u.motif, via: p.a }", rewritten)
            self.assertNotIn("sa in identity::songs, sb in identity::songs", rewritten)

            with self.assertRaisesRegex(ValueError, "got 0"):
                rewrite_ordinal_prejoin(fixture)

    def test_factors_only_the_motif_pair_witnesses(self):
        with tempfile.TemporaryDirectory(prefix="a10-pair-witnesses-") as tmp:
            fixture = Path(tmp)
            (fixture / "brix").mkdir()
            music = fixture / "brix/music.brix"
            original_pairs = """rel derived shared_progressions = select { a: x.song, b: y.song, signature: x.signature }
  from x in progressions_heard, y in progressions_heard, sa in identity::songs, sb in identity::songs
  where x.signature == y.signature && sa.id == x.song && sb.id == y.song && sa.ordinal < sb.ordinal
"""
            motif_branches = """rel derived motif_via = select { song: p.b, motif: u.motif, via: p.a }
  from p in shared_progressions, u in catalogue::motif_uses where u.song == p.a
rel derived motif_via_rev = select { song: p.a, motif: u.motif, via: p.b }
  from p in shared_progressions, u in catalogue::motif_uses where u.song == p.b
rel derived motif_via_both = union distinct motif_via, motif_via_rev
"""
            music.write_text(original_pairs + motif_branches)

            rewrite_factor_pair_witnesses(fixture)

            rewritten = music.read_text()
            self.assertIn(original_pairs, rewritten)
            self.assertIn(
                "rel derived shared_progression_neighbors = select { a: p.a, b: p.b } from p in shared_progressions",
                rewritten,
            )
            self.assertIn(
                "from p in shared_progression_neighbors, u in catalogue::motif_uses where u.song == p.a",
                rewritten,
            )
            self.assertIn(
                "from p in shared_progression_neighbors, u in catalogue::motif_uses where u.song == p.b",
                rewritten,
            )
            self.assertIn("rel derived motif_via_both = union distinct motif_via, motif_via_rev", rewritten)

            with self.assertRaisesRegex(ValueError, "got 0"):
                rewrite_factor_pair_witnesses(fixture)

    def test_compact_storage_is_enabled_only_for_fresh_worlds(self):
        with tempfile.TemporaryDirectory(prefix="a10-compact-storage-") as tmp:
            fixture = Path(tmp)
            (fixture / "src").mkdir()
            source = fixture / "src/lib.rs"
            source.write_text(
                """fn open(path: &Path) -> Result<Model, WorldError> {
    WorldSession::open(path).map(|session| Self { session })
}
"""
            )

            rewrite_compact_storage(fixture)

            rewritten = source.read_text()
            self.assertNotIn(".map(|session| Self { session })", rewritten)
            self.assertIn(".and_then(|mut session| {", rewritten)
            fresh_gate = "if session.current_revision() == 0 {\n                    session.enable_compact_storage()?;\n                }"
            self.assertIn(fresh_gate, rewritten)
            self.assertEqual(rewritten.count("enable_compact_storage()?"), 1)
            self.assertLess(
                rewritten.index("if session.current_revision() == 0"),
                rewritten.index("session.enable_compact_storage()?"),
            )
            self.assertLess(
                rewritten.index("session.enable_compact_storage()?"),
                rewritten.index("Ok(Self { session })"),
            )

            with self.assertRaisesRegex(ValueError, "got 0"):
                rewrite_compact_storage(fixture)


if __name__ == "__main__":
    unittest.main()
