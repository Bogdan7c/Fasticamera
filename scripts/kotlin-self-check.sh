#!/usr/bin/env bash
# Самопроверка чистой Kotlin-логики: замер слива кодера, развязанная запись пакетов, журнал пакетов системного MP4,
# путь пакета в журнал «Speed & Encoder» (encoder_output, muxer_write), разбор параметра запуска `raw_scene`, отказ от повтора старого интента (`LaunchReplayGuard`).
#
# Компилирует EncoderDrainTiming.kt, DecoupledPacketWriter.kt, EncoderExperiment.kt, MuxerPacketJournal.kt,
# FilePtsMapper.kt, PacketClocks.kt, EncoderOutputJournal.kt, VideoDrainTelemetry.kt, MuxerWriteTelemetry.kt,
# PacketJournalSetup.kt, QueueHandoff.kt, RawSceneLaunchPin.kt, LaunchReplayGuard.kt и проверки
# android/app/src/test/kotlin/dev/fasticamera/{EncoderDrainSelfCheck,MuxerPacketJournalSelfCheck,PacketPathSelfCheck,
# RawSceneLaunchPinSelfCheck,LaunchReplayGuardSelfCheck}.kt встроенным компилятором Kotlin из кэша Gradle
# (ничего не скачивает и не добавляет в зависимости приложения) и запускает проверки на обычной JVM.
# Нужно: JDK, один раз собранный проект (кэш ~/.gradle заполнен), ANDROID_HOME (android.jar нужен только для
# ссылки на MediaFormat в EncoderExperiment.kt: тела методов Android в самопроверке не вызываются).
#
# Выход: 0 — все проверки прошли; 1 — проверка упала; 2 — нет компилятора, stdlib или android.jar.
set -euo pipefail

repository_root="$(cd "$(dirname "${BASH_SOURCE[0]}")/.." && pwd)"
kotlin_sources="$repository_root/android/app/src/main/kotlin/dev/fasticamera"
self_check_directory="$repository_root/android/app/src/test/kotlin/dev/fasticamera"
gradle_cache="${GRADLE_USER_HOME:-$HOME/.gradle}/caches/modules-2/files-2.1"
android_home="${ANDROID_HOME:-$HOME/Android/Sdk}"

# Самый новый jar артефакта из кэша Gradle (порядок по версии).
newest_jar() {
    local group="$1" artifact="$2"
    find "$gradle_cache/$group/$artifact" -name "$artifact-[0-9]*.jar" ! -name '*-sources.jar' 2>/dev/null | sort -V | tail -n 1
}

compiler_jar="$(newest_jar org.jetbrains.kotlin kotlin-compiler-embeddable)"
if [[ -z "$compiler_jar" ]]; then
    echo "нет kotlin-compiler-embeddable в кэше Gradle ($gradle_cache): соберите проект один раз (android/gradlew assembleDebug)" >&2
    exit 2
fi
# Остальные jar компилятора той же версии, что и он сам.
compiler_version="$(basename "$compiler_jar" .jar | sed 's/^kotlin-compiler-embeddable-//')"
jar_of_version() {
    find "$gradle_cache/org.jetbrains.kotlin/$1/$compiler_version" -name "$1-$compiler_version.jar" 2>/dev/null | head -n 1
}
stdlib_jar="$(jar_of_version kotlin-stdlib)"
compiler_classpath="$compiler_jar:$stdlib_jar:$(jar_of_version kotlin-reflect):$(jar_of_version kotlin-script-runtime):$(jar_of_version kotlin-daemon-embeddable)"
for extra in "org.jetbrains.intellij.deps trove4j" "org.jetbrains.kotlinx kotlinx-coroutines-core-jvm" "org.jetbrains annotations"; do
    # shellcheck disable=SC2086
    compiler_classpath="$compiler_classpath:$(newest_jar $extra)"
done
android_jar="$(find "$android_home/platforms" -maxdepth 2 -name android.jar 2>/dev/null | sort -V | tail -n 1)"
if [[ -z "$stdlib_jar" || -z "$android_jar" ]]; then
    echo "нет kotlin-stdlib $compiler_version в кэше Gradle или android.jar в $android_home/platforms" >&2
    exit 2
fi

output_directory="$(mktemp -d)"
trap 'rm -rf "$output_directory"' EXIT

java -cp "$compiler_classpath" org.jetbrains.kotlin.cli.jvm.K2JVMCompiler \
    -no-stdlib -no-reflect -nowarn -cp "$stdlib_jar:$android_jar" -d "$output_directory" \
    "$kotlin_sources/EncoderDrainTiming.kt" \
    "$kotlin_sources/DecoupledPacketWriter.kt" \
    "$kotlin_sources/EncoderExperiment.kt" \
    "$kotlin_sources/MuxerPacketJournal.kt" \
    "$kotlin_sources/FilePtsMapper.kt" \
    "$kotlin_sources/PacketClocks.kt" \
    "$kotlin_sources/EncoderOutputJournal.kt" \
    "$kotlin_sources/VideoDrainTelemetry.kt" \
    "$kotlin_sources/MuxerWriteTelemetry.kt" \
    "$kotlin_sources/PacketJournalSetup.kt" \
    "$kotlin_sources/QueueHandoff.kt" \
    "$kotlin_sources/RawSceneLaunchPin.kt" \
    "$kotlin_sources/LaunchReplayGuard.kt" \
    "$self_check_directory/EncoderDrainSelfCheck.kt" \
    "$self_check_directory/MuxerPacketJournalSelfCheck.kt" \
    "$self_check_directory/PacketPathSelfCheck.kt" \
    "$self_check_directory/RawSceneLaunchPinSelfCheck.kt" \
    "$self_check_directory/LaunchReplayGuardSelfCheck.kt"

# Пять независимых самопроверок: падение одной не должно скрыть остальные, итоговый код — худший из них.
exit_code=0
java -cp "$output_directory:$stdlib_jar:$android_jar" dev.fasticamera.EncoderDrainSelfCheckKt || exit_code=1
java -cp "$output_directory:$stdlib_jar:$android_jar" dev.fasticamera.MuxerPacketJournalSelfCheckKt || exit_code=1
java -cp "$output_directory:$stdlib_jar:$android_jar" dev.fasticamera.PacketPathSelfCheckKt || exit_code=1
java -cp "$output_directory:$stdlib_jar:$android_jar" dev.fasticamera.RawSceneLaunchPinSelfCheckKt || exit_code=1
java -cp "$output_directory:$stdlib_jar:$android_jar" dev.fasticamera.LaunchReplayGuardSelfCheckKt || exit_code=1
exit "$exit_code"
