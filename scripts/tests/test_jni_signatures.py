"""Сверка JNI-шва «Rust зовёт Kotlin» для открытия видеокодера: дескриптор в ``jni_sig!``, список ``JValue::`` и
параметры Kotlin-метода обязаны совпасть.

Почему это нужно. JNI-вызов ``env.call_method(.., jni_sig!("(..).."), &[..])`` собирается на Android и на ПК не
проверяется ни компилятором Rust, ни Kotlin: разошедшийся дескриптор не ломает сборку, а падает на телефоне
(``NoSuchMethodError``) в момент первой записи. Здесь расхождение ловится на ПК.

Проверяется на каждую из трёх точек входа (продуктовая запись, ``.mov`` и видеопроба):
* дескриптор параметров из ``jni_sig!`` равен дескриптору, выведенному из списка параметров Kotlin-метода;
* возвращаемый класс совпадает;
* виды значений ``JValue::`` (``Int``/``Bool``/``Object``/``Long``) идут в том же порядке, что символы дескриптора.
"""

from __future__ import annotations

import re
import sys
import unittest
from dataclasses import dataclass
from pathlib import Path

REPOSITORY = Path(__file__).resolve().parents[2]
RUST_DIRECTORY = REPOSITORY / "crates/android-shell/src/android"
KOTLIN_DIRECTORY = REPOSITORY / "android/app/src/main/kotlin/dev/fasticamera"
KOTLIN_PACKAGE_PATH = "dev/fasticamera"

# Примитивы и известные ссылочные типы Kotlin → дескриптор JNI. Новый тип в параметрах — явная ошибка теста, а не
# молчаливый пропуск: его надо добавить сюда осознанно.
KOTLIN_TO_JNI = {
    "Int": "I",
    "Long": "J",
    "Boolean": "Z",
    "Float": "F",
    "Double": "D",
    "String": "Ljava/lang/String;",
    "ByteArray": "[B",
}

# Какой вид ``JValue::`` обязан стоять на месте символа дескриптора (ссылки — на ``L`` и ``[``).
JVALUE_FOR_DESCRIPTOR = {"I": "Int", "J": "Long", "Z": "Bool", "F": "Float", "D": "Double", "L": "Object", "[": "Object"}


@dataclass(frozen=True)
class OpenEntryPoint:
    """Одна точка входа: Rust-файл с вызовом, имя метода и Kotlin-файл, где метод объявлен."""

    label: str
    rust_file: str
    method: str
    kotlin_file: str


ENTRY_POINTS = (
    OpenEntryPoint("продуктовая запись", "video_recorder.rs", "open", "VideoMediaCodecBridge.kt"),
    OpenEntryPoint("запись .mov", "mov_recorder.rs", "openMov", "VideoMediaCodecBridge.kt"),
    OpenEntryPoint("видеопроба", "video_probe_recorder.rs", "open", "VideoProbeRecorder.kt"),
)


@dataclass(frozen=True)
class RustCall:
    descriptor_parameters: str
    descriptor_return: str
    jvalue_kinds: list[str]


def rust_call(source: str, method: str) -> RustCall:
    """Находит единственный ``call_method(.., jni_str!("method"), jni_sig!(".."), &[..])`` и разбирает его."""
    pattern = re.compile(
        r'jni_str!\("' + re.escape(method) + r'"\),\s*jni_sig!\("\(([^)]*)\)([^"]+)"\),\s*&\[(.*?)\n\s*\],',
        re.DOTALL,
    )
    matches = pattern.findall(source)
    if len(matches) != 1:
        raise AssertionError(f"вызов {method!r} должен быть в Rust ровно один, найдено {len(matches)}")
    parameters, returned, arguments = matches[0]
    return RustCall(parameters, returned, re.findall(r"JValue::(\w+)\(", arguments))


def split_top_level(text: str) -> list[str]:
    """Режет список параметров по запятым вне скобок (на случай ``List<String>`` и значений по умолчанию)."""
    parts, depth, current = [], 0, ""
    for char in text:
        if char in "<(":
            depth += 1
        elif char in ">)":
            depth -= 1
        if char == "," and depth == 0:
            parts.append(current)
            current = ""
        else:
            current += char
    if current.strip():
        parts.append(current)
    return [part.strip() for part in parts if part.strip()]


def kotlin_method(source: str, method: str) -> tuple[str, str]:
    """Дескриптор параметров и возвращаемый дескриптор Kotlin-метода ``fun method(..): Type``."""
    match = re.search(r"\bfun " + re.escape(method) + r"\(", source)
    if match is None:
        raise AssertionError(f"в Kotlin нет метода {method!r}")
    depth, index = 1, match.end()
    while depth:
        depth += {"(": 1, ")": -1}.get(source[index], 0)
        index += 1
    parameter_text = source[match.end() : index - 1]
    parameters = ""
    for parameter in split_top_level(parameter_text):
        type_name = parameter.split(":", 1)[1].split("=")[0].strip()
        if type_name not in KOTLIN_TO_JNI:
            raise AssertionError(f"тип {type_name!r} параметра {parameter!r} не описан в KOTLIN_TO_JNI")
        parameters += KOTLIN_TO_JNI[type_name]
    returned = re.match(r"\s*:\s*(\w+)", source[index:])
    if returned is None:
        raise AssertionError(f"у метода {method!r} не указан возвращаемый тип")
    return parameters, f"L{KOTLIN_PACKAGE_PATH}/{returned.group(1)};"


def descriptor_symbols(parameters: str) -> list[str]:
    """Дескриптор параметров как список символов: ``I``, ``Z``, ``Ljava/lang/String;``, ``[B``."""
    return re.findall(r"\[*(?:L[^;]+;|[A-Z])", parameters)


def problems_of(rust_source: str, kotlin_source: str, method: str) -> list[str]:
    """Все расхождения Rust и Kotlin по одному вызову (пусто — совпало)."""
    call = rust_call(rust_source, method)
    kotlin_parameters, kotlin_return = kotlin_method(kotlin_source, method)
    problems = []
    if call.descriptor_parameters != kotlin_parameters:
        problems.append(
            f"дескриптор Rust ({call.descriptor_parameters}) не равен параметрам Kotlin ({kotlin_parameters})"
        )
    if call.descriptor_return != kotlin_return:
        problems.append(f"возврат Rust ({call.descriptor_return}) не равен Kotlin ({kotlin_return})")
    expected_kinds = [
        JVALUE_FOR_DESCRIPTOR["[" if symbol.startswith("[") else symbol[0]]
        for symbol in descriptor_symbols(call.descriptor_parameters)
    ]
    if call.jvalue_kinds != expected_kinds:
        problems.append(
            f"значения JValue ({len(call.jvalue_kinds)} шт.: {call.jvalue_kinds}) не соответствуют дескриптору "
            f"({len(expected_kinds)} шт.: {expected_kinds})"
        )
    return problems


class OpenEntryPointsMatchKotlinTests(unittest.TestCase):
    def test_every_open_call_matches_its_kotlin_method(self) -> None:
        for entry in ENTRY_POINTS:
            with self.subTest(entry.label):
                rust_source = (RUST_DIRECTORY / entry.rust_file).read_text(encoding="utf-8")
                kotlin_source = (KOTLIN_DIRECTORY / entry.kotlin_file).read_text(encoding="utf-8")

                self.assertEqual(problems_of(rust_source, kotlin_source, entry.method), [])

    def test_the_operating_rate_is_the_last_int_of_every_open_call(self) -> None:
        for entry in ENTRY_POINTS:
            with self.subTest(entry.label):
                rust_source = (RUST_DIRECTORY / entry.rust_file).read_text(encoding="utf-8")
                kotlin_source = (KOTLIN_DIRECTORY / entry.kotlin_file).read_text(encoding="utf-8")

                call = rust_call(rust_source, entry.method)
                kotlin_parameters, _ = kotlin_method(kotlin_source, entry.method)

                self.assertTrue(call.descriptor_parameters.endswith("II"), "последний параметр Int")
                self.assertTrue(kotlin_parameters.endswith("I"))
                self.assertEqual(call.jvalue_kinds[-1], "Int")
                self.assertRegex(rust_source, r"JValue::Int\(req\.operating_rate_fps\),\s*\],")


class ComparatorCatchesDriftTests(unittest.TestCase):
    """Сама сверка должна ронять разошедшийся шов, иначе её зелёный цвет ничего не значит."""

    RUST = """
        env.call_method(&recorder, jni_str!("open"), jni_sig!("(Ljava/lang/String;IZ)Ldev/fasticamera/Session;"),
            &[
                JValue::Object(&name),
                JValue::Int(req.width),
                JValue::Bool(req.flag),
            ],
        )
    """
    KOTLIN = "fun open(name: String, width: Int, flag: Boolean): Session {"

    def test_a_matching_pair_has_no_problems(self) -> None:
        self.assertEqual(problems_of(self.RUST, self.KOTLIN, "open"), [])

    def test_an_extra_kotlin_parameter_is_reported(self) -> None:
        kotlin = "fun open(name: String, width: Int, flag: Boolean, operatingRateFps: Int): Session {"

        problems = problems_of(self.RUST, kotlin, "open")

        self.assertTrue(any("дескриптор Rust" in problem for problem in problems), problems)

    def test_a_missing_jvalue_argument_is_reported(self) -> None:
        rust = self.RUST.replace("                JValue::Bool(req.flag),\n", "")

        problems = problems_of(rust, self.KOTLIN, "open")

        self.assertTrue(any("JValue" in problem for problem in problems), problems)

    def test_a_wrong_jvalue_kind_is_reported(self) -> None:
        rust = self.RUST.replace("JValue::Int(req.width)", "JValue::Long(req.width)")

        problems = problems_of(rust, self.KOTLIN, "open")

        self.assertTrue(any("JValue" in problem for problem in problems), problems)

    def test_a_different_return_class_is_reported(self) -> None:
        kotlin = self.KOTLIN.replace("Session", "Other")

        problems = problems_of(self.RUST, kotlin, "open")

        self.assertTrue(any("возврат" in problem for problem in problems), problems)

    def test_an_unknown_kotlin_type_is_an_error_not_a_silent_pass(self) -> None:
        with self.assertRaises(AssertionError):
            kotlin_method("fun open(uri: Uri): Session {", "open")


if __name__ == "__main__":
    sys.exit(unittest.main())
