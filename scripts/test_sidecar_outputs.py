import hashlib
from pathlib import Path
import tempfile
import unittest

from verify_package import validate_sidecar_outputs


class SidecarOutputTests(unittest.TestCase):
    def setUp(self):
        self.temporary = tempfile.TemporaryDirectory()
        self.addCleanup(self.temporary.cleanup)
        self.root = Path(self.temporary.name)
        self.output = self.root / "output"
        self.output.mkdir()
        self.danmaku = self.output / "episode.danmaku.ass"
        self.danmaku.write_text(
            "[Script Info]\nScriptType: v4.00+\n[V4+ Styles]\n"
            "Style: Default,Arial,40\n[Events]\n"
            "Format: Layer, Start, End, Style, Name, MarginL, MarginR, MarginV, Effect, Text\n",
            encoding="utf-8",
        )
        self.components = [{"name": "danmaku-ass", "path": str(self.danmaku), "omissions": 0}]

    def test_valid_empty_pool_retains_file_and_digest_proofs(self):
        results = validate_sidecar_outputs(self.components, self.output)
        self.assertEqual([item["count"] for item in results], [0])
        self.assertEqual(results[0]["sha256"], hashlib.sha256(self.danmaku.read_bytes()).hexdigest())

    def test_malformed_ass_is_rejected(self):
        self.danmaku.write_text("[Events]\nFormat: Text\n", encoding="utf-8")
        with self.assertRaises(ValueError):
            validate_sidecar_outputs(self.components, self.output)

    def test_outside_paths_are_rejected(self):
        outside = self.root / self.danmaku.name
        outside.write_bytes(self.danmaku.read_bytes())
        with self.assertRaises(ValueError):
            validate_sidecar_outputs([dict(self.components[0], path=str(outside))], self.output)

    def test_unreported_sidecar_files_are_rejected(self):
        for filename in ("episode.en.human.1.raw.json", "episode.danmaku.xml", "episode.danmaku.jsonl",
                         "episode.en.human.1.srt", "episode.en.human.1.ass"):
            with self.subTest(filename=filename):
                path = self.output / filename
                path.touch()
                with self.assertRaises(ValueError):
                    validate_sidecar_outputs(self.components, self.output)
                path.unlink()

    def test_one_file_per_subtitle_track(self):
        subtitles = []
        for subtitle_format in ("srt", "ass"):
            path = self.output / f"episode.en.human.1.{subtitle_format}"
            path.write_text("synthetic", encoding="utf-8")
            subtitles.append({"name": f"subtitle-1-{subtitle_format}", "path": str(path)})
            results = validate_sidecar_outputs(self.components + subtitles[-1:], self.output)
            self.assertEqual(results[-1]["path"], path.name)
            path.unlink()
        for subtitle in subtitles:
            Path(subtitle["path"]).write_text("synthetic", encoding="utf-8")
        with self.assertRaises(ValueError):
            validate_sidecar_outputs(self.components + subtitles, self.output)


if __name__ == "__main__":
    unittest.main()
