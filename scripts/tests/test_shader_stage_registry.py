"""Тесты проверки реестра шейдерных стадий (`scripts/check_shader_stage_registry.py`).

Поведение проверяется на временных «игрушечных» репозиториях через запуск самого скрипта:
смотрим код возврата и текст ошибок, то есть то, что увидит CI. Последний класс — проверка
настоящего репозитория.
"""

from __future__ import annotations

import subprocess
import sys
import tempfile
import textwrap
import unittest
from pathlib import Path

SCRIPTS_DIR = Path(__file__).resolve().parent.parent
REPO_ROOT = SCRIPTS_DIR.parent
SCRIPT_PATH = SCRIPTS_DIR / "check_shader_stage_registry.py"

EXIT_OK, EXIT_PROBLEMS = 0, 1

REGISTRY_HEADER = """
[meta]
layers = ["processing_zoom", "denoise", "stabilization"]
exclusion_classes = ["ui", "bench"]
"""

# Минимальный заголовок механизма сводки и правильный близнец, которые используют тесты.
SUMMARY_HEADER_SOURCE = "// механизм сводки\n"
GOOD_TWIN_SOURCE = '#include "shader_summary.glsl"\n#define SHADER_SUMMARY_BINDING 5\n#include "body.comp"\n'


def run_check(repo_root: Path, *extra_arguments: str) -> subprocess.CompletedProcess[str]:
    """Запускает проверку так же, как CI."""
    return subprocess.run(
        [sys.executable, str(SCRIPT_PATH), "--repo", str(repo_root), *extra_arguments],
        capture_output=True,
        text=True,
        check=False,
    )


class FakeRepositoryTestCase(unittest.TestCase):
    """База: временный репозиторий с реестром и шейдерами."""

    def setUp(self) -> None:
        self._temp_dir = tempfile.TemporaryDirectory()
        self.addCleanup(self._temp_dir.cleanup)
        self.repo = Path(self._temp_dir.name)
        (self.repo / "scripts").mkdir()

    def write_file(self, relative_path: str, text: str = "void main() {}\n") -> None:
        path = self.repo / relative_path
        path.parent.mkdir(parents=True, exist_ok=True)
        path.write_text(text, encoding="utf-8")

    def write_registry(self, entries_text: str) -> None:
        (self.repo / "scripts" / "shader_stage_registry.toml").write_text(
            REGISTRY_HEADER + textwrap.dedent(entries_text), encoding="utf-8"
        )

    def assert_passes(self) -> subprocess.CompletedProcess[str]:
        result = run_check(self.repo)
        self.assertEqual(result.returncode, EXIT_OK, result.stdout + result.stderr)
        return result

    def assert_fails_with(self, expected_text: str) -> subprocess.CompletedProcess[str]:
        result = run_check(self.repo)
        self.assertEqual(result.returncode, EXIT_PROBLEMS, result.stdout + result.stderr)
        self.assertIn(expected_text, result.stderr)
        return result


class RegistrationTests(FakeRepositoryTestCase):
    EXCLUDED_UI_ENTRY = """
        [[entry]]
        name = "ui"
        status = "excluded"
        class = "ui"
        reason = "интерфейс"
        patterns = ["crates/ui/shaders/ui_*"]
    """

    def test_every_shader_registered_exactly_once_passes(self) -> None:
        self.write_file("crates/ui/shaders/ui_shape.frag")
        self.write_file("crates/ui/shaders/ui_shape.vert")
        self.write_registry(self.EXCLUDED_UI_ENTRY)
        result = self.assert_passes()
        self.assertIn("шейдеров 2", result.stdout)

    def test_unregistered_shader_fails_and_names_the_file(self) -> None:
        self.write_file("crates/ui/shaders/ui_shape.frag")
        self.write_file("crates/ui/shaders/brand_new_stage.comp")
        self.write_registry(self.EXCLUDED_UI_ENTRY)
        result = self.assert_fails_with("unregistered shader stage: crates/ui/shaders/brand_new_stage.comp")
        self.assertIn("summary/copied/planned/excluded", result.stderr)

    def test_file_matching_two_entries_is_ambiguous(self) -> None:
        self.write_file("crates/ui/shaders/ui_shape.frag")
        self.write_registry(
            self.EXCLUDED_UI_ENTRY
            + """
            [[entry]]
            name = "ui_again"
            status = "excluded"
            class = "ui"
            reason = "дубль"
            patterns = ["crates/*/shaders/ui_shape.frag"]
            """
        )
        result = self.assert_fails_with("ambiguous")
        self.assertIn("`ui`", result.stderr)
        self.assertIn("`ui_again`", result.stderr)

    def test_stale_pattern_matching_nothing_fails(self) -> None:
        self.write_file("crates/ui/shaders/ui_shape.frag")
        self.write_registry(
            self.EXCLUDED_UI_ENTRY.replace(
                'patterns = ["crates/ui/shaders/ui_*"]',
                'patterns = ["crates/ui/shaders/ui_*", "crates/ui/shaders/deleted_long_ago.comp"]',
            )
        )
        self.assert_fails_with("deleted_long_ago.comp")

    def test_glsl_includes_are_not_shader_stages(self) -> None:
        self.write_file("crates/ui/shaders/ui_shape.frag")
        self.write_file("crates/ui/shaders/ui_common.glsl")  # заголовок: в реестр вносить не нужно
        self.write_registry(self.EXCLUDED_UI_ENTRY)
        self.assert_passes()

    def test_tools_shaders_are_discovered_at_any_depth(self) -> None:
        self.write_file("crates/ui/shaders/ui_shape.frag")
        self.write_file("tools/device-probe/native/shaders/sum.comp")
        self.write_registry(self.EXCLUDED_UI_ENTRY)
        self.assert_fails_with("tools/device-probe/native/shaders/sum.comp")

    def test_brace_patterns_with_empty_alternative_match_all_variants(self) -> None:
        for variant in ("stage.comp", "stage_awb.comp"):
            self.write_file(f"crates/ui/shaders/{variant}")
        self.write_registry(
            """
            [[entry]]
            name = "bench"
            status = "excluded"
            class = "bench"
            reason = "стенд"
            patterns = ["crates/ui/shaders/stage{,_awb}.comp"]
            """
        )
        result = self.assert_passes()
        self.assertIn("шейдеров 2", result.stdout)


class SchemaTests(FakeRepositoryTestCase):
    def test_excluded_entry_without_reason_fails(self) -> None:
        self.write_file("crates/ui/shaders/ui_shape.frag")
        self.write_registry(
            """
            [[entry]]
            name = "ui"
            status = "excluded"
            class = "ui"
            patterns = ["crates/ui/shaders/ui_*"]
            """
        )
        self.assert_fails_with("нет обязательного поля `reason`")

    def test_unknown_layer_fails(self) -> None:
        self.write_file("crates/ui/shaders/stage.comp")
        self.write_registry(
            """
            [[entry]]
            name = "stage"
            status = "planned"
            layer = "no_such_layer"
            session = "04"
            reason = "позже"
            patterns = ["crates/ui/shaders/stage.comp"]
            """
        )
        self.assert_fails_with("no_such_layer")

    def test_missing_registry_fails(self) -> None:
        self.write_file("crates/ui/shaders/stage.comp")
        self.assert_fails_with("реестр не найден")


class SummaryTwinTests(FakeRepositoryTestCase):
    SUMMARY_ENTRY = """
        [[entry]]
        name = "tail"
        status = "summary"
        layer = "processing_zoom"
        summary_stage = "video_tail"
        patterns = ["crates/isp/shaders/tail.comp"]
    """

    def setUp(self) -> None:
        super().setUp()
        self.write_file("crates/isp/shaders/tail.comp")
        self.write_file("crates/isp/shaders/body.comp")
        # Заголовок механизма лежит в общем каталоге подключений, как в настоящем репозитории.
        self.write_file("crates/gpu-vulkan/shaders/shader_summary.glsl", SUMMARY_HEADER_SOURCE)
        self.write_registry(
            self.SUMMARY_ENTRY
            + """
            [[entry]]
            name = "body_bench"
            status = "excluded"
            class = "bench"
            reason = "подключаемое тело, отдельной стадии нет"
            patterns = ["crates/isp/shaders/body.comp"]
            """
        )

    def test_summary_without_twin_fails(self) -> None:
        result = self.assert_fails_with("tail_summary.comp")
        self.assertIn("близнеца", result.stderr)

    def test_twin_with_header_and_binding_passes_and_is_not_unregistered(self) -> None:
        self.write_file("crates/isp/shaders/tail_summary.comp", GOOD_TWIN_SOURCE)
        result = run_check(self.repo, "--list")
        self.assertEqual(result.returncode, EXIT_OK, result.stdout + result.stderr)
        # В строке записи `tail` два файла: обычный и близнец.
        tail_row = next(line for line in result.stdout.splitlines() if line.startswith("tail "))
        self.assertIn("|      2 |", tail_row)

    def test_twin_without_summary_header_include_fails(self) -> None:
        self.write_file(
            "crates/isp/shaders/tail_summary.comp", '#define SHADER_SUMMARY_BINDING 5\n#include "body.comp"\n'
        )
        self.assert_fails_with("не подключает `shader_summary.glsl`")

    def test_twin_without_binding_define_fails(self) -> None:
        self.write_file("crates/isp/shaders/tail_summary.comp", '#include "shader_summary.glsl"\n')
        self.assert_fails_with("не определяет `SHADER_SUMMARY_BINDING`")

    def test_commented_out_include_and_define_do_not_count(self) -> None:
        self.write_file(
            "crates/isp/shaders/tail_summary.comp",
            '// #include "shader_summary.glsl"\n/* #define SHADER_SUMMARY_BINDING 5 */\n',
        )
        result = self.assert_fails_with("не подключает `shader_summary.glsl`")
        self.assertIn("не определяет `SHADER_SUMMARY_BINDING`", result.stderr)

    def test_header_included_transitively_through_own_directory_include(self) -> None:
        # близнец -> wrapper.glsl (рядом) -> shader_summary.glsl (в общем каталоге gpu-vulkan)
        self.write_file("crates/isp/shaders/wrapper.glsl", '#include "shader_summary.glsl"\n')
        self.write_file(
            "crates/isp/shaders/tail_summary.comp",
            '#include "wrapper.glsl"\n#define SHADER_SUMMARY_BINDING 7\n',
        )
        self.assert_passes()

    def test_unresolvable_include_fails(self) -> None:
        self.write_file(
            "crates/isp/shaders/tail_summary.comp",
            '#include "nowhere.glsl"\n#define SHADER_SUMMARY_BINDING 7\n',
        )
        self.assert_fails_with("не найдено подключение nowhere.glsl")

    def test_orphan_twin_without_summary_plain_file_is_unregistered(self) -> None:
        # близнец, чей обычный файл не в записи summary, самостоятельно в реестр не попадает
        self.write_file("crates/isp/shaders/tail_summary.comp", GOOD_TWIN_SOURCE)
        self.write_file("crates/isp/shaders/other_summary.comp", GOOD_TWIN_SOURCE)
        self.assert_fails_with("unregistered shader stage: crates/isp/shaders/other_summary.comp")


class ExtraStageTests(FakeRepositoryTestCase):
    """`extra_stages`: один проход шейдера отдаёт вторую стадию журнала другого слоя (например, `video_warp`)."""

    TAIL_ENTRY = """
        [[entry]]
        name = "tail"
        status = "summary"
        layer = "processing_zoom"
        summary_stage = "video_tail"
        patterns = ["crates/isp/shaders/tail_{ha,warp}.comp"]
        extra_stages = [
            { summary_stage = "video_warp", layer = "stabilization", patterns = ["crates/isp/shaders/tail_warp.comp"] },
        ]
    """

    def setUp(self) -> None:
        super().setUp()
        self.write_file("crates/gpu-vulkan/shaders/shader_summary.glsl", SUMMARY_HEADER_SOURCE)
        for variant in ("ha", "warp"):
            self.write_file(f"crates/isp/shaders/tail_{variant}.comp")
            self.write_file(f"crates/isp/shaders/tail_{variant}_summary.comp", GOOD_TWIN_SOURCE)
        self.write_file("crates/isp/shaders/body.comp")

    def with_tail_entry(self, tail_entry: str) -> None:
        self.write_registry(
            tail_entry
            + """
            [[entry]]
            name = "body_bench"
            status = "excluded"
            class = "bench"
            reason = "подключаемое тело"
            patterns = ["crates/isp/shaders/body.comp"]
            """
        )

    def test_extra_stage_over_a_subset_of_the_entry_files_passes_and_is_listed_with_its_layer(self) -> None:
        self.with_tail_entry(self.TAIL_ENTRY)
        result = run_check(self.repo, "--list")
        self.assertEqual(result.returncode, EXIT_OK, result.stdout + result.stderr)
        row = next(line for line in result.stdout.splitlines() if line.startswith("tail/video_warp"))
        self.assertIn("stabilization", row)
        self.assertIn("|      1 |", row, "в дополнительную стадию входит один обычный файл варианта warp")
        # Файлы стадии не считаются дважды: запись `tail` по-прежнему держит все свои файлы (2 обычных + 2 близнеца).
        tail_row = next(line for line in result.stdout.splitlines() if line.startswith("tail "))
        self.assertIn("|      4 |", tail_row)

    def test_extra_stage_with_a_pattern_that_finds_nothing_is_stale(self) -> None:
        self.with_tail_entry(self.TAIL_ENTRY.replace("tail_warp.comp\"]", "tail_gone.comp\"]"))
        result = self.assert_fails_with("stale pattern")
        self.assertIn("video_warp", result.stderr)

    def test_extra_stage_may_not_grab_a_file_of_another_entry(self) -> None:
        self.with_tail_entry(self.TAIL_ENTRY.replace('patterns = ["crates/isp/shaders/tail_warp.comp"]', 'patterns = ["crates/isp/shaders/body.comp"]'))
        result = self.assert_fails_with("body.comp")
        self.assertIn("не относится к самой записи", result.stderr)

    def test_extra_stage_with_unknown_layer_or_missing_field_fails(self) -> None:
        self.with_tail_entry(self.TAIL_ENTRY.replace('layer = "stabilization"', 'layer = "nowhere"'))
        self.assert_fails_with("слой 'nowhere' не объявлен")
        self.with_tail_entry(self.TAIL_ENTRY.replace('summary_stage = "video_warp", ', ""))
        self.assert_fails_with("нет обязательного поля `summary_stage`")

    def test_extra_stage_name_may_not_repeat_the_entry_stage_or_another_entry(self) -> None:
        self.with_tail_entry(self.TAIL_ENTRY.replace('summary_stage = "video_warp"', 'summary_stage = "video_tail"'))
        self.assert_fails_with("повторяется внутри записи")
        # Та же стадия журнала у другой записи.
        self.write_file("crates/isp/shaders/other.comp")
        self.write_file("crates/isp/shaders/other_summary.comp", GOOD_TWIN_SOURCE)
        self.with_tail_entry(
            self.TAIL_ENTRY
            + """
            [[entry]]
            name = "other"
            status = "summary"
            layer = "stabilization"
            summary_stage = "video_warp"
            patterns = ["crates/isp/shaders/other.comp"]
            """
        )
        self.assert_fails_with("объявлена и записью `tail`, и записью `other`")

    def test_cpu_read_extra_stage_is_listed_as_copied_and_its_files_still_belong_to_the_entry_with_twins(self) -> None:
        self.with_tail_entry(
            self.TAIL_ENTRY.replace(
                'summary_stage = "video_warp", layer = "stabilization", ',
                'summary_stage = "video_warp", layer = "stabilization", source = "cpu_read", ',
            )
        )
        result = run_check(self.repo, "--list")
        self.assertEqual(result.returncode, EXIT_OK, result.stdout + result.stderr)
        row = next(line for line in result.stdout.splitlines() if line.startswith("tail/video_warp"))
        self.assertIn("| copied", row)
        self.assertIn("CPU читает целиком", row)
        # Запись по-прежнему требует близнецов у своих файлов: источник стадии это не отменяет.
        tail_row = next(line for line in result.stdout.splitlines() if line.startswith("tail "))
        self.assertIn("| summary", tail_row)

    def test_extra_stage_with_an_unknown_source_fails_and_names_the_allowed_ones(self) -> None:
        self.with_tail_entry(
            self.TAIL_ENTRY.replace(
                'summary_stage = "video_warp", ', 'summary_stage = "video_warp", source = "magic", '
            )
        )
        result = self.assert_fails_with("неизвестный источник `source` 'magic'")
        self.assertIn("twin, cpu_read", result.stderr)

    def test_cpu_read_stage_still_may_not_grab_a_file_of_another_entry(self) -> None:
        self.with_tail_entry(
            self.TAIL_ENTRY.replace(
                'summary_stage = "video_warp", layer = "stabilization", patterns = ["crates/isp/shaders/tail_warp.comp"]',
                'summary_stage = "video_warp", layer = "stabilization", source = "cpu_read", '
                'patterns = ["crates/isp/shaders/body.comp"]',
            )
        )
        self.assert_fails_with("не относится к самой записи")

    def test_extra_stages_are_allowed_only_for_summary_entries(self) -> None:
        self.write_file("crates/ui/shaders/ui_shape.frag")
        self.write_registry(
            """
            [[entry]]
            name = "ui"
            status = "excluded"
            class = "ui"
            reason = "интерфейс"
            patterns = ["crates/ui/shaders/ui_*"]
            extra_stages = [{ summary_stage = "x", layer = "stabilization", patterns = ["crates/ui/shaders/ui_*"] }]
            """
        )
        self.assert_fails_with("допустимо только у записей со статусом `summary`")


class CopiedStatusTests(FakeRepositoryTestCase):
    """Статус `copied`: решения копируются как есть в запись журнала (плитки выравнивания, FR33)."""

    COPIED_ENTRY = """
        [[entry]]
        name = "tile_align"
        status = "copied"
        layer = "denoise"
        journal_record = "denoise_align"
        patterns = ["crates/motion/shaders/tile_align.comp"]
    """

    def test_copied_entry_needs_no_twin_and_is_listed_with_its_journal_record(self) -> None:
        self.write_file("crates/motion/shaders/tile_align.comp")
        self.write_registry(self.COPIED_ENTRY)
        self.assert_passes()
        result = run_check(self.repo, "--list")
        row = next(line for line in result.stdout.splitlines() if line.startswith("tile_align"))
        for expected in ("denoise", "copied", "`denoise_align`"):
            self.assertIn(expected, row)

    def test_copied_entry_without_journal_record_fails(self) -> None:
        self.write_file("crates/motion/shaders/tile_align.comp")
        self.write_registry(self.COPIED_ENTRY.replace('journal_record = "denoise_align"\n', ""))
        self.assert_fails_with("нет обязательного поля `journal_record`")

    def test_copied_entry_may_not_carry_extra_stages(self) -> None:
        self.write_file("crates/motion/shaders/tile_align.comp")
        self.write_registry(
            self.COPIED_ENTRY.replace(
                "patterns = [", 'extra_stages = [{ summary_stage = "x", layer = "denoise", patterns = ["a"] }]\n        patterns = ['
            )
        )
        self.assert_fails_with("допустимо только у записей со статусом `summary`")


class ListOutputTests(FakeRepositoryTestCase):
    def test_list_prints_stage_layer_status_and_session(self) -> None:
        self.write_file("crates/denoise/shaders/hot.comp")
        self.write_registry(
            """
            [[entry]]
            name = "denoise_hot"
            status = "planned"
            layer = "denoise"
            session = "04"
            reason = "решения шумодава"
            patterns = ["crates/denoise/shaders/hot.comp"]
            """
        )
        result = run_check(self.repo, "--list")
        self.assertEqual(result.returncode, EXIT_OK, result.stdout + result.stderr)
        row = next(line for line in result.stdout.splitlines() if line.startswith("denoise_hot"))
        for expected in ("denoise", "planned", "04", "решения шумодава"):
            self.assertIn(expected, row)


class RealRepositoryTests(unittest.TestCase):
    """Настоящий репозиторий: каждый шейдер внесён в реестр, у каждой сводной стадии есть близнец."""

    # Новая шейдерная стадия без записи в реестре (или стадия со сводкой без близнеца) роняет этот тест.
    def test_real_repository_registry_is_consistent(self) -> None:
        result = run_check(REPO_ROOT)
        self.assertEqual(result.returncode, EXIT_OK, result.stdout + result.stderr)

    def test_real_video_tail_declares_the_warp_stage_of_the_stabilization_layer_for_warp_variants_only(self) -> None:
        result = run_check(REPO_ROOT, "--list")
        self.assertEqual(result.returncode, EXIT_OK, result.stdout + result.stderr)
        row = next(line for line in result.stdout.splitlines() if line.startswith("video_tail/video_warp"))
        self.assertIn("stabilization", row)
        # 2 цвета × 3 способа вывода = 6 обычных файлов варианта с варпом (у `ha` стадии нет).
        self.assertIn("|      6 |", row)

    def test_real_ae_tiles_are_read_by_the_cpu_from_the_awb_variants_of_the_front_pass_and_of_the_first_denoise_pass(self) -> None:
        result = run_check(REPO_ROOT, "--list")
        self.assertEqual(result.returncode, EXIT_OK, result.stdout + result.stderr)
        row = next(line for line in result.stdout.splitlines() if line.startswith("front_levels/ae_tiles"))
        self.assertIn("exposure", row)
        self.assertIn("| copied", row)
        # 2 формата RAW × (передний проход, area-box) + 2 × (шумодав, area-box шумодава) = 8 файлов `_awb`.
        self.assertIn("|      8 |", row)
        # `front_levels` остаётся записью со сводкой по зонам и своими близнецами.
        levels_row = next(line for line in result.stdout.splitlines() if line.startswith("front_levels "))
        self.assertIn("| summary", levels_row)

    def test_real_denoise_stages_have_twins_per_stage_and_the_tile_alignment_is_copied_into_its_record(self) -> None:
        result = run_check(REPO_ROOT, "--list")
        self.assertEqual(result.returncode, EXIT_OK, result.stdout + result.stderr)
        rows = {line.split("|")[0].strip(): line for line in result.stdout.splitlines()}
        # Горячие: обычный и f16-вариант; память и выдача — по одному файлу; чистка — четыре режима (близнецы считаются).
        expected_files = {"denoise_hot": "4", "denoise_temporal": "2", "denoise_readout": "2", "denoise_spatial": "8"}
        for name, files in expected_files.items():
            self.assertIn("| summary", rows[name], name)
            self.assertIn(f"`{name}`", rows[name], name)
            self.assertIn(f"|      {files} |", rows[name], name)
        self.assertIn("| copied", rows["denoise_tile_align"])
        self.assertIn("`denoise_align`", rows["denoise_tile_align"])
        # Остальные шейдеры оценки движения и проход применения патчей исключены с причиной, а не «спланированы».
        for name in ("denoise_hot_apply", "denoise_motion_pyramid", "denoise_motion_noise", "denoise_motion_solver"):
            self.assertIn("| excluded", rows[name], name)
        self.assertFalse(any("| planned" in line and "| denoise " in line for line in rows.values()))


if __name__ == "__main__":
    unittest.main()
