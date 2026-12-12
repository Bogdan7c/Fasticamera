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


def without_line_comments(source: str) -> str:
    """Убирает строчные комментарии ``// …``: Kotlin разрешает их между параметрами, а в них бывают скобки и двоеточия.

    Строк с ``//`` внутри сигнатур открытия нет; комментарий вне сигнатуры разбору не мешает.
    """
    return re.sub(r"//[^\n]*", "", source)


def kotlin_method(source: str, method: str) -> tuple[str, str]:
    """Дескриптор параметров и возвращаемый дескриптор Kotlin-метода ``fun method(..): Type``."""
    source = without_line_comments(source)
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


class KotlinParserTests(unittest.TestCase):
    def test_comments_between_parameters_are_ignored(self) -> None:
        source = """
        fun open(
            // ширина кадра (в пикселях): скобки и двоеточия в комментарии
            width: Int,
            flag: Boolean, // хвостовой комментарий: тоже (со скобками)
        ): ProductVideoSession {
        """

        self.assertEqual(kotlin_method(source, "open"), ("IZ", f"L{KOTLIN_PACKAGE_PATH}/ProductVideoSession;"))
        self.assertEqual(kotlin_parameter_names(source, "open"), ["width", "flag"])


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


def kotlin_parameter_names(source: str, method: str) -> list[str]:
    """Имена параметров Kotlin-метода по порядку (``fun open(a: Int, b: String)`` → ``["a", "b"]``)."""
    source = without_line_comments(source)
    match = re.search(r"\bfun " + re.escape(method) + r"\(", source)
    if match is None:
        raise AssertionError(f"в Kotlin нет метода {method!r}")
    depth, index = 1, match.end()
    while depth:
        depth += {"(": 1, ")": -1}.get(source[index], 0)
        index += 1
    return [parameter.split(":", 1)[0].strip() for parameter in split_top_level(source[match.end() : index - 1])]


def camel_case(snake_name: str) -> str:
    """``max_b_frames`` → ``maxBFrames``: так Rust-поле запроса называется в Kotlin."""
    head, *tail = snake_name.split("_")
    return head + "".join(part.capitalize() for part in tail)


class EncoderParametersKeepTheirMeaningTests(unittest.TestCase):
    """Дескриптор не отличает один ``Int`` от другого: порядок смысла сверяем по именам параметров."""

    # Хвост параметров каждого вызова: поля запроса Rust по порядку (последним всегда стоит рабочая частота кодера).
    TAILS = {
        "open": ("packet_journal_code", "max_b_frames", "muxer_write_code", "operating_rate_fps"),
        "openMov": ("packet_journal_code", "journal_backend_code", "max_b_frames", "operating_rate_fps"),
    }

    def test_the_tail_of_each_open_call_is_the_same_named_fields_in_rust_and_kotlin(self) -> None:
        for entry in ENTRY_POINTS:
            expected = self.TAILS.get(entry.method)
            if expected is None or entry.kotlin_file != "VideoMediaCodecBridge.kt":
                continue
            with self.subTest(entry.label):
                rust_source = (RUST_DIRECTORY / entry.rust_file).read_text(encoding="utf-8")
                kotlin_source = (KOTLIN_DIRECTORY / entry.kotlin_file).read_text(encoding="utf-8")

                rust_arguments = re.findall(r"JValue::Int\(req\.(\w+)\)", rust_call_text(rust_source, entry.method))
                kotlin_names = kotlin_parameter_names(kotlin_source, entry.method)

                self.assertEqual(tuple(rust_arguments[-len(expected) :]), expected)
                self.assertEqual(tuple(kotlin_names[-len(expected) :]), tuple(camel_case(name) for name in expected))

    def test_the_wire_values_of_the_encoder_switches_are_the_same_in_rust_and_kotlin(self) -> None:
        rust = (REPOSITORY / "crates/android-shell/src/encoder_experiment.rs").read_text(encoding="utf-8")
        kotlin = (KOTLIN_DIRECTORY / "EncoderExperiment.kt").read_text(encoding="utf-8")

        rust_not_set = re.search(r"pub const NOT_SET_WIRE_VALUE: i32 = (-?\d+);", rust)
        kotlin_not_set = re.search(r"const val MAX_B_FRAMES_NOT_SET = (-?\d+)", kotlin)
        self.assertIsNotNone(rust_not_set)
        self.assertIsNotNone(kotlin_not_set)
        self.assertEqual(rust_not_set.group(1), kotlin_not_set.group(1))

        for rust_variant, kotlin_variant in (("Inline", "INLINE"), ("Decoupled", "DECOUPLED")):
            rust_code = re.search(r"Self::" + rust_variant + r" => (\d+),", rust)
            kotlin_code = re.search(kotlin_variant + r"\((\d+), ", kotlin)
            self.assertIsNotNone(rust_code, rust_variant)
            self.assertIsNotNone(kotlin_code, kotlin_variant)
            self.assertEqual(rust_code.group(1), kotlin_code.group(1), rust_variant)


# ---- Нативные методы Kotlin -> Rust (`external fun` в NativeBridge ↔ `native_method!` ↔ функция в jni_exports.rs) ----

JNI_EXPORTS = REPOSITORY / "crates/fasticamera-app/src/jni_exports.rs"
NATIVE_BRIDGE = KOTLIN_DIRECTORY / "NativeBridge.kt"

# Тип параметра Kotlin → (тип в `native_method!` и в сигнатуре Rust-функции).
KOTLIN_TO_RUST_TYPE = {"Int": "jint", "Long": "jlong", "Boolean": "bool"}

# Нативные методы с горячим путём журнала: у них много `Long` подряд, и дескриптор JNI порядок не проверяет вовсе.
JOURNAL_NATIVE_METHODS = ("journalMuxerPacket", "journalEncoderOutput")


def snake_case(camel_name: str) -> str:
    """``writeStartNs`` → ``write_start_ns``: так параметр Kotlin называется в Rust."""
    return re.sub(r"(?<!^)(?=[A-Z])", "_", camel_name).lower()


def kotlin_external_parameters(source: str, method: str) -> list[tuple[str, str]]:
    """Параметры ``external fun method(..)`` Kotlin по порядку: ``(имя в snake_case, тип Rust)``."""
    source = without_line_comments(source)
    match = re.search(r"external fun " + re.escape(method) + r"\(", source)
    if match is None:
        raise AssertionError(f"в Kotlin нет `external fun {method}`")
    depth, index = 1, match.end()
    while depth:
        depth += {"(": 1, ")": -1}.get(source[index], 0)
        index += 1
    parameters = []
    for parameter in split_top_level(source[match.end() : index - 1]):
        name, type_name = (part.strip() for part in parameter.split(":", 1))
        if type_name not in KOTLIN_TO_RUST_TYPE:
            raise AssertionError(f"тип {type_name!r} параметра {name!r} не описан в KOTLIN_TO_RUST_TYPE")
        parameters.append((snake_case(name), KOTLIN_TO_RUST_TYPE[type_name]))
    return parameters


def native_method_parameters(source: str, rust_name: str) -> list[tuple[str, str]]:
    """Параметры метода в ``native_method! { static fn rust_name(..) }``: ``(имя, тип)`` по порядку."""
    match = re.search(r"static fn " + re.escape(rust_name) + r"\((.*?)\),\s*error_policy", source, re.DOTALL)
    if match is None:
        raise AssertionError(f"в jni_exports.rs нет native_method! для {rust_name}")
    return [tuple(part.strip() for part in item.split(":", 1)) for item in split_top_level(match.group(1))]


def rust_function_parameters(source: str, rust_name: str) -> list[tuple[str, str]]:
    """Параметры функции ``fn rust_name<'local>(_env, _class, ..)`` после ``env`` и ``class``: ``(имя, тип)``."""
    match = re.search(r"\nfn " + re.escape(rust_name) + r"<'local>\((.*?)\) -> jni::errors::Result", source, re.DOTALL)
    if match is None:
        raise AssertionError(f"в jni_exports.rs нет функции {rust_name}")
    parameters = [tuple(part.strip() for part in item.split(":", 1)) for item in split_top_level(match.group(1))]
    return parameters[2:]


def native_method_problems(kotlin_source: str, rust_source: str, kotlin_name: str) -> list[str]:
    """Расхождения трёх описаний одного нативного метода (пусто — совпали по именам, типам и порядку)."""
    rust_name = snake_case(kotlin_name)
    kotlin = kotlin_external_parameters(kotlin_source, kotlin_name)
    registered = native_method_parameters(rust_source, rust_name)
    function = rust_function_parameters(rust_source, rust_name)
    problems = []
    if kotlin != registered:
        problems.append(f"Kotlin {kotlin} не равен native_method! {registered}")
    if registered != function:
        problems.append(f"native_method! {registered} не равен функции Rust {function}")
    return problems


class NativeJournalMethodsTests(unittest.TestCase):
    """Порядок и имена параметров нативных вызовов журнала: три ``Long`` подряд дескриптор не различает."""

    def test_each_journal_native_method_has_the_same_names_types_and_order_everywhere(self) -> None:
        kotlin = NATIVE_BRIDGE.read_text(encoding="utf-8")
        rust = JNI_EXPORTS.read_text(encoding="utf-8")

        for method in JOURNAL_NATIVE_METHODS:
            with self.subTest(method):
                self.assertEqual(native_method_problems(kotlin, rust, method), [])

    def test_swapping_two_longs_in_kotlin_is_reported(self) -> None:
        kotlin = NATIVE_BRIDGE.read_text(encoding="utf-8")
        rust = JNI_EXPORTS.read_text(encoding="utf-8")
        for method, first, second in (
            ("journalMuxerPacket", "writeStartNs: Long", "writeNs: Long"),
            ("journalEncoderOutput", "busyNs: Long", "releaseNs: Long"),
        ):
            with self.subTest(method):
                swapped = kotlin.replace(first, "@@").replace(second, first).replace("@@", second)
                self.assertNotEqual(swapped, kotlin)

                self.assertNotEqual(native_method_problems(swapped, rust, method), [])

    def test_swapping_two_longs_in_the_rust_function_is_reported(self) -> None:
        kotlin = NATIVE_BRIDGE.read_text(encoding="utf-8")
        rust = JNI_EXPORTS.read_text(encoding="utf-8")
        swapped = rust.replace("    write_start_ns: jlong,\n    write_ns: jlong,\n    buffered", "    write_ns: jlong,\n    write_start_ns: jlong,\n    buffered")
        self.assertNotEqual(swapped, rust)

        self.assertNotEqual(native_method_problems(kotlin, swapped, "journalMuxerPacket"), [])

    def test_a_parameter_missing_from_the_registered_method_is_reported(self) -> None:
        kotlin = NATIVE_BRIDGE.read_text(encoding="utf-8")
        rust = JNI_EXPORTS.read_text(encoding="utf-8")
        shorter = rust.replace("            release_ns: jlong,\n            handoff_wait_ns: jlong,\n            queue_depth: jint\n", "            handoff_wait_ns: jlong,\n            queue_depth: jint\n")
        self.assertNotEqual(shorter, rust)

        self.assertNotEqual(native_method_problems(kotlin, shorter, "journalEncoderOutput"), [])


def forwarder_arguments(source: str, bridge_method: str) -> list[str]:
    """Имена аргументов вызова ``NativeBridge.bridge_method(..)`` в Kotlin-переходнике (по порядку)."""
    source = without_line_comments(source)
    match = re.search(r"NativeBridge\." + re.escape(bridge_method) + r"\(", source)
    if match is None:
        raise AssertionError(f"в переходнике нет вызова NativeBridge.{bridge_method}")
    depth, index = 1, match.end()
    while depth:
        depth += {"(": 1, ")": -1}.get(source[index], 0)
        index += 1
    return [argument.strip() for argument in split_top_level(source[match.end() : index - 1])]


def forwarder_problems(forwarder_source: str, bridge_source: str, bridge_method: str) -> list[str]:
    """Расхождение порядка: что переходник передаёт в ``NativeBridge`` и как называет свои параметры."""
    bridge_names = [name for name, _ in kotlin_external_parameters(bridge_source, bridge_method)]
    expected = [camel for camel in kotlin_parameter_names(bridge_source, bridge_method)]
    passed = forwarder_arguments(forwarder_source, bridge_method)
    own = kotlin_parameter_names(forwarder_source, "accept")
    problems = []
    if len(bridge_names) != len(passed) or passed != expected:
        problems.append(f"переходник передаёт {passed}, у NativeBridge.{bridge_method} параметры {expected}")
    if own != expected:
        problems.append(f"параметры accept переходника {own} не равны параметрам NativeBridge {expected}")
    return problems


class NativeSinkForwardersTests(unittest.TestCase):
    """Переходники ``Native*Sink`` передают много ``Long`` подряд позиционно: порядок сверяем по именам."""

    FORWARDERS = (("NativeMuxerPacketSink.kt", "journalMuxerPacket"), ("NativeEncoderOutputSink.kt", "journalEncoderOutput"))

    def test_each_forwarder_passes_the_arguments_in_the_order_of_the_native_declaration(self) -> None:
        bridge = NATIVE_BRIDGE.read_text(encoding="utf-8")

        for file_name, method in self.FORWARDERS:
            with self.subTest(file_name):
                forwarder = (KOTLIN_DIRECTORY / file_name).read_text(encoding="utf-8")

                self.assertEqual(forwarder_problems(forwarder, bridge, method), [])

    def test_two_swapped_arguments_in_a_forwarder_are_reported(self) -> None:
        bridge = NATIVE_BRIDGE.read_text(encoding="utf-8")
        for file_name, method, first, second in (
            ("NativeMuxerPacketSink.kt", "journalMuxerPacket", "writeStartNs,\n            writeNs,", "writeNs,\n            writeStartNs,"),
            ("NativeEncoderOutputSink.kt", "journalEncoderOutput", "busyNs,\n            releaseNs,", "releaseNs,\n            busyNs,"),
        ):
            with self.subTest(file_name):
                forwarder = (KOTLIN_DIRECTORY / file_name).read_text(encoding="utf-8")
                swapped = forwarder.replace(first, second)
                self.assertNotEqual(swapped, forwarder)

                self.assertNotEqual(forwarder_problems(swapped, bridge, method), [])


# ---- Зеркала констант Kotlin <-> Rust (коды провода журнала) ----


def kotlin_constants(source: str) -> dict[str, int]:
    """Все ``const val ИМЯ = число`` Kotlin-файла (``0L`` и ``-1`` тоже)."""
    return {name: int(value) for name, value in re.findall(r"const val (\w+) = (-?\d+)L?\b", source)}


def rust_constants(source: str) -> dict[str, int]:
    """Все ``const ИМЯ: тип = число;`` Rust-файла (включая ``pub``)."""
    return {name: int(value) for name, value in re.findall(r"const (\w+): [iu]\d+ = (-?\d+);", source)}


class JournalWireConstantsTests(unittest.TestCase):
    """Коды и стражи провода журнала одинаковы в Kotlin и Rust: расхождение дало бы неверные записи молча."""

    def test_the_journal_levels_match_the_shell_contract(self) -> None:
        kotlin = (KOTLIN_DIRECTORY / "EncoderOutputJournal.kt").read_text(encoding="utf-8")
        rust = rust_constants((REPOSITORY / "crates/shell-contract/src/video_recorder.rs").read_text(encoding="utf-8"))

        for kotlin_level, rust_name in (("OFF", "WIRE_OFF"), ("PACKETS", "WIRE_PACKETS"), ("PACKETS_AND_TIMING", "WIRE_PACKETS_AND_TIMING")):
            match = re.search(r"\b" + kotlin_level + r"\((\d+)\)", kotlin)
            self.assertIsNotNone(match, kotlin_level)
            self.assertEqual(int(match.group(1)), rust[rust_name], kotlin_level)

    def test_the_backend_and_write_mode_codes_match(self) -> None:
        kotlin = kotlin_constants((KOTLIN_DIRECTORY / "EncoderOutputJournal.kt").read_text(encoding="utf-8"))
        contract = rust_constants((REPOSITORY / "crates/shell-contract/src/video_recorder.rs").read_text(encoding="utf-8"))
        intake = rust_constants((REPOSITORY / "crates/fasticamera-app/src/video_recording/encoder_output_packets.rs").read_text(encoding="utf-8"))

        self.assertEqual(kotlin["BACKEND_SYSTEM_MP4"], contract["WIRE_SYSTEM_MP4"])
        self.assertEqual(kotlin["BACKEND_RUST_MOV"], contract["WIRE_RUST_MOV"])
        self.assertEqual(kotlin["BACKEND_RUST_MP4"], contract["WIRE_RUST_MP4"])
        self.assertEqual(kotlin["WRITE_MODE_INLINE"], intake["WRITE_MODE_CODE_INLINE"])
        self.assertEqual(kotlin["WRITE_MODE_DECOUPLED"], intake["WRITE_MODE_CODE_DECOUPLED"])

    def test_the_absent_value_guards_and_packet_codes_match(self) -> None:
        kotlin = kotlin_constants((KOTLIN_DIRECTORY / "MuxerPacketJournal.kt").read_text(encoding="utf-8"))
        wire = rust_constants((REPOSITORY / "crates/fasticamera-app/src/video_recording/journal_wire.rs").read_text(encoding="utf-8"))
        packets = rust_constants((REPOSITORY / "crates/fasticamera-app/src/video_recording/system_mp4_packets.rs").read_text(encoding="utf-8"))

        self.assertEqual(kotlin["ABSENT_NS"], wire["ABSENT_NS"])
        self.assertEqual(kotlin["ABSENT_COUNT"], wire["ABSENT_COUNT"])
        self.assertLess(kotlin["ABSENT_NS"], 0, "страж не может быть настоящим значением: ноль — значение")
        self.assertEqual(kotlin["TRACK_VIDEO"], packets["TRACK_CODE_VIDEO"])
        self.assertEqual(kotlin["TRACK_AUDIO"], packets["TRACK_CODE_AUDIO"])
        self.assertEqual(kotlin["OUTCOME_WRITTEN"], packets["OUTCOME_CODE_WRITTEN"])
        self.assertEqual(kotlin["OUTCOME_DROPPED_NEGATIVE_PTS"], packets["OUTCOME_CODE_DROPPED_NEGATIVE_PTS"])


def rust_call_text(source: str, method: str) -> str:
    """Текст аргументов ``&[..]`` единственного вызова ``method`` (для сверки имён полей запроса)."""
    pattern = re.compile(r'jni_str!\("' + re.escape(method) + r'"\).*?&\[(.*?)\n\s*\],', re.DOTALL)
    matches = pattern.findall(source)
    if len(matches) != 1:
        raise AssertionError(f"вызов {method!r} должен быть в Rust ровно один, найдено {len(matches)}")
    return matches[0]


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
