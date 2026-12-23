"""Проверка состава сборки телефона на синтетических ELF и APK: что находит, что пропускает и когда отказывается."""

from __future__ import annotations

import struct
import subprocess
import sys
import tempfile
import unittest
import zipfile
from pathlib import Path

SCRIPT_PATH = Path(__file__).resolve().parent.parent / "check-apk-composition.py"
EXIT_CLEAN, EXIT_FOUND, EXIT_UNCHECKABLE = 0, 1, 2

SYMBOL_MARKERS = (
    "_ZN14shell_contract5turns5table9TurnTable",
    "_ZN14shell_contract5turns4seat7current",
    "_ZN11render_loop14vulkan_backend6camera7session13CameraSession23collect_scheduled_steps",
    "_ZN16raw_frame_stream6stream16RawFrameProducer26expect_viewfinder_overflow",
    "_ZN11render_loop14vulkan_backend6camera13white_balance11replay_gate10ReplayGate4view",
)
STRING_MARKER = "создан потоком "
PC_CONTENT = (*SYMBOL_MARKERS, STRING_MARKER)


def elf(*texts: str, stripped: bool = False) -> bytes:
    """Минимальный ELF64: заголовок, тексты и таблица секций (с `.symtab`, если не `stripped`)."""
    body = "\0".join(texts).encode()
    section_types = (0, 1) if stripped else (0, 1, 2)
    section_offset = 64 + len(body)
    header = bytearray(64)
    header[:6] = b"\x7fELF\x02\x01"
    struct.pack_into("<Q", header, 0x28, section_offset)
    struct.pack_into("<HH", header, 0x3A, 64, len(section_types))
    sections = b"".join(struct.pack("<II", 0, kind) + bytes(56) for kind in section_types)
    return bytes(header) + body + sections


class CompositionTests(unittest.TestCase):
    def setUp(self) -> None:
        self._temp_dir = tempfile.TemporaryDirectory()
        self.addCleanup(self._temp_dir.cleanup)
        self.folder = Path(self._temp_dir.name)

    def write(self, name: str, content: bytes) -> Path:
        path = self.folder / name
        path.write_bytes(content)
        return path

    def apk(self, libraries: dict[str, bytes]) -> Path:
        path = self.folder / "app.apk"
        with zipfile.ZipFile(path, "w", zipfile.ZIP_DEFLATED) as archive:
            for name, content in libraries.items():
                archive.writestr(f"lib/arm64-v8a/{name}", content)
        return path

    def run_check(self, artifact: Path, reference: Path | None = None) -> subprocess.CompletedProcess[str]:
        reference = reference or self.write("pc-binary", elf(*PC_CONTENT))
        return subprocess.run([sys.executable, str(SCRIPT_PATH), str(artifact), str(reference)],
                              capture_output=True, text=True, check=False)

    def assert_exit(self, result: subprocess.CompletedProcess[str], code: int) -> None:
        self.assertEqual(result.returncode, code, result.stdout + result.stderr)

    def test_library_without_markers_is_clean(self) -> None:
        self.assert_exit(self.run_check(self.write("libfasticamera.so", elf("5turns8blocking"))), EXIT_CLEAN)

    def test_each_marker_alone_is_reported(self) -> None:
        for marker in (*PC_CONTENT, "пошаговый водитель: очередь ходов распущена"):
            with self.subTest(marker=marker):
                result = self.run_check(self.write("libfasticamera.so", elf("other", marker)))
                self.assert_exit(result, EXIT_FOUND)
                self.assertIn("libfasticamera.so", result.stderr)

    def test_apk_library_is_unpacked_and_checked_by_strings_when_stripped(self) -> None:
        clean = self.run_check(self.apk({"libfasticamera.so": elf("5turns5table", stripped=True)}))
        self.assert_exit(clean, EXIT_CLEAN)
        self.assertIn("проверены только строки", clean.stdout)

        dirty = self.run_check(self.apk({"libfasticamera.so": elf(STRING_MARKER, stripped=True)}))
        self.assert_exit(dirty, EXIT_FOUND)

    def test_apk_without_the_application_library_cannot_be_checked(self) -> None:
        self.assert_exit(self.run_check(self.apk({"libother.so": elf()})), EXIT_UNCHECKABLE)

    def test_marker_absent_from_the_pc_binary_means_the_check_would_be_empty(self) -> None:
        reference = self.write("pc-binary", elf(*SYMBOL_MARKERS))
        result = self.run_check(self.write("libfasticamera.so", elf()), reference)
        self.assert_exit(result, EXIT_UNCHECKABLE)
        self.assertIn(STRING_MARKER, result.stderr)

    def test_stripped_pc_binary_cannot_prove_anything(self) -> None:
        reference = self.write("pc-binary", elf(*PC_CONTENT, stripped=True))
        self.assert_exit(self.run_check(self.write("libfasticamera.so", elf()), reference), EXIT_UNCHECKABLE)

    def test_missing_or_foreign_artifact_cannot_be_checked(self) -> None:
        self.assert_exit(self.run_check(self.folder / "absent.so"), EXIT_UNCHECKABLE)
        self.assert_exit(self.run_check(self.write("libfasticamera.so", b"not an elf")), EXIT_UNCHECKABLE)


if __name__ == "__main__":
    unittest.main()
