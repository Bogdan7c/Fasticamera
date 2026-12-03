"""Тесты оркестратора CI и параллельного раннера Python-тестов."""

from __future__ import annotations

import os
import subprocess
import sys
import tempfile
import unittest
from pathlib import Path

SCRIPTS_DIR = Path(__file__).resolve().parent.parent
CI_CHECKS_SH = SCRIPTS_DIR / "ci-checks.sh"
RUN_PY_TESTS = SCRIPTS_DIR / "run-python-tests.py"


class CiChecksScriptTest(unittest.TestCase):
    def test_no_args_and_unknown_stage_return_usage_code_64(self) -> None:
        no_args = subprocess.run([str(CI_CHECKS_SH)], capture_output=True, text=True, check=False)
        self.assertEqual(no_args.returncode, 64, no_args.stderr)

        unknown = subprocess.run([str(CI_CHECKS_SH), "no-such-stage"], capture_output=True, text=True, check=False)
        self.assertEqual(unknown.returncode, 64, unknown.stderr)
        self.assertIn("неизвестная стадия", unknown.stderr)

    def test_compute_ci_jobs_respects_budget_and_override(self) -> None:
        snippet = (
            f'source "{CI_CHECKS_SH}"; '
            'echo "$(FASTICAMERA_CI_JOBS= compute_ci_jobs 16) '
            '$(FASTICAMERA_CI_JOBS= compute_ci_jobs 4) '
            '$(FASTICAMERA_CI_JOBS= compute_ci_jobs 2) '
            '$(FASTICAMERA_CI_JOBS=5 compute_ci_jobs 16)"'
        )
        completed = subprocess.run(["bash", "-c", snippet], capture_output=True, text=True, check=False)
        self.assertEqual(completed.returncode, 0, completed.stderr)
        self.assertEqual(completed.stdout.strip(), "12 3 2 5")

    def test_parallel_fast_stages_run_and_report_in_requested_order(self) -> None:
        # Запускаем в обратном порядке (module-size раньше boundaries), проверяем порядок итога.
        completed = subprocess.run(
            [str(CI_CHECKS_SH), "module-size", "boundaries"],
            capture_output=True,
            text=True,
            check=False,
        )
        self.assertEqual(completed.returncode, 0, completed.stderr)
        idx_mod = completed.stderr.find("  ok    module-size")
        idx_bnd = completed.stderr.find("  ok    boundaries")
        self.assertNotEqual(idx_mod, -1, completed.stderr)
        self.assertNotEqual(idx_bnd, -1, completed.stderr)
        self.assertLess(idx_mod, idx_bnd, "таблица итога должна сохранять порядок аргументов")

    def test_stages_run_non_interactively_with_closed_stdin_and_cat_pager(self) -> None:
        # Проверяем, что стадии получают PAGER=cat, GIT_PAGER=cat и пустой stdin (/dev/null),
        # поэтому ни одна дочерняя команда не может зависнуть в ожидании ввода с клавиатуры.
        snippet = (
            f'source "{CI_CHECKS_SH}"; '
            'stage_boundaries() { '
            '  local stdin_data; stdin_data="$(cat)"; '
            '  echo "PAGER=$PAGER GIT_PAGER=$GIT_PAGER STDIN_LEN=${#stdin_data}"; '
            '}; '
            'main boundaries'
        )
        completed = subprocess.run(
            ["bash", "-c", snippet],
            input="should-not-reach-stage\n",
            capture_output=True,
            text=True,
            check=False,
        )
        self.assertEqual(completed.returncode, 0, completed.stderr)
        self.assertIn("PAGER=cat GIT_PAGER=cat STDIN_LEN=0", completed.stdout)


class ParallelPythonRunnerTest(unittest.TestCase):
    def test_runner_executes_all_passing_modules_and_counts_tests(self) -> None:
        with tempfile.TemporaryDirectory() as tmp:
            tdir = Path(tmp)
            (tdir / "test_alpha.py").write_text(
                "import unittest\nclass A(unittest.TestCase):\n    def test_one(self): self.assertEqual(1, 1)\n",
                encoding="utf-8",
            )
            (tdir / "test_beta.py").write_text(
                "import unittest\nclass B(unittest.TestCase):\n"
                "    def test_one(self): self.assertTrue(True)\n"
                "    def test_two(self): self.assertTrue(True)\n",
                encoding="utf-8",
            )
            completed = subprocess.run(
                [sys.executable, str(RUN_PY_TESTS), "--tests-dir", str(tdir), "--jobs", "2"],
                capture_output=True,
                text=True,
                check=False,
            )
            self.assertEqual(completed.returncode, 0, completed.stderr)
            self.assertIn("2/2 модулей (3 тестов)", completed.stderr)

    def test_runner_fails_and_prints_output_when_any_module_fails(self) -> None:
        with tempfile.TemporaryDirectory() as tmp:
            tdir = Path(tmp)
            (tdir / "test_good.py").write_text(
                "import unittest\nclass G(unittest.TestCase):\n    def test_ok(self): pass\n",
                encoding="utf-8",
            )
            (tdir / "test_bad.py").write_text(
                "import unittest\nclass B(unittest.TestCase):\n"
                "    def test_fail(self): self.fail('boom-marker')\n",
                encoding="utf-8",
            )
            env = os.environ.copy()
            env.pop("FASTICAMERA_CI_JOBS", None)
            completed = subprocess.run(
                [sys.executable, str(RUN_PY_TESTS), "--tests-dir", str(tdir), "--jobs", "2"],
                env=env,
                capture_output=True,
                text=True,
                check=False,
            )
            self.assertEqual(completed.returncode, 1, completed.stderr)
            self.assertIn("FAIL: test_bad", completed.stderr)
            self.assertIn("boom-marker", completed.stderr)


if __name__ == "__main__":
    unittest.main()
