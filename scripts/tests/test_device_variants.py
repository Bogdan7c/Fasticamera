"""Варианты сборки в скриптах телефона: пакеты, остановка прочих, запрет удаления данных приложения.

Функции `scripts/lib/common.sh` вызываются настоящим bash (телефон не нужен): проверяем, что они
печатают, а не что вызвали.
"""

from __future__ import annotations

import subprocess
import unittest
from pathlib import Path

SCRIPTS_DIR = Path(__file__).resolve().parent.parent
COMMON_SH = SCRIPTS_DIR / "lib" / "common.sh"

PACKAGES = {
    "debug": "dev.fasticamera.debug",
    "release": "dev.fasticamera",
}


def bash(snippet: str) -> subprocess.CompletedProcess[str]:
    """Выполняет `snippet` после `source common.sh`."""
    return subprocess.run(
        ["bash", "-c", f'source "{COMMON_SH}"; {snippet}'],
        capture_output=True,
        text=True,
        check=False,
    )


class VariantPackagesTest(unittest.TestCase):
    def test_every_variant_has_its_own_package(self) -> None:
        for variant, package in PACKAGES.items():
            with self.subTest(variant=variant):
                completed = bash(f"package_for_variant {variant}")
                self.assertEqual(completed.returncode, 0, completed.stderr)
                self.assertEqual(completed.stdout.strip(), package)

    def test_unknown_variant_is_an_error_not_a_guess(self) -> None:
        completed = bash("package_for_variant nightly")
        self.assertNotEqual(completed.returncode, 0)
        self.assertEqual(completed.stdout.strip(), "")

    def test_other_packages_are_all_variants_except_own(self) -> None:
        for variant in PACKAGES:
            with self.subTest(variant=variant):
                completed = bash(f"other_variant_packages {variant}")
                self.assertEqual(completed.returncode, 0, completed.stderr)
                expected = sorted(package for name, package in PACKAGES.items() if name != variant)
                self.assertEqual(sorted(completed.stdout.split()), expected)

    def test_other_packages_of_unknown_variant_fail_without_output(self) -> None:
        completed = bash("other_variant_packages nightly")
        self.assertNotEqual(completed.returncode, 0)
        self.assertEqual(completed.stdout.strip(), "")

    def test_rec_variant_is_gone(self) -> None:
        """Сборка `rec` ушла (FR88): вариант не знаком скриптам, а не молча принимается за другой."""
        completed = bash("package_for_variant rec")
        self.assertNotEqual(completed.returncode, 0)
        self.assertEqual(completed.stdout.strip(), "")

    def test_apk_lives_where_gradle_puts_it(self) -> None:
        for variant in PACKAGES:
            with self.subTest(variant=variant):
                completed = bash(f"unset FASTICAMERA_APK_PATH; apk_path_for_variant {variant}")
                self.assertEqual(completed.returncode, 0, completed.stderr)
                self.assertTrue(
                    completed.stdout.strip().endswith(f"android/app/build/outputs/apk/{variant}/app-{variant}.apk"),
                    completed.stdout,
                )


class AppDataSafetyTest(unittest.TestCase):
    """Удаление пакета стирает `Android/data/<пакет>/files` с неперенесёнными сценами RAW и старыми сериями."""

    def test_no_script_uninstalls_or_clears_app_data(self) -> None:
        forbidden = ("uninstall", "pm clear ", "pm clear\n")
        scanned = [*SCRIPTS_DIR.glob("*.sh"), *(SCRIPTS_DIR / "lib").glob("*.sh")]
        self.assertTrue(scanned, "не нашли ни одного скрипта: тест ничего не проверяет")
        for script in scanned:
            text = script.read_text(encoding="utf-8")
            for fragment in forbidden:
                if script == COMMON_SH and fragment == "uninstall":
                    # Единственное разрешённое упоминание — предупреждение в комментарии.
                    code_lines = [line for line in text.splitlines() if not line.lstrip().startswith("#")]
                    self.assertFalse(any("uninstall" in line for line in code_lines), script.name)
                    continue
                self.assertNotIn(fragment, text, f"{script.name}: опасная команда {fragment!r}")


if __name__ == "__main__":
    unittest.main()
