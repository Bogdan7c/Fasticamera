package dev.fasticamera

import android.app.Activity
import android.content.Context
import android.content.Intent
import android.net.Uri
import android.os.Environment
import android.os.Handler
import android.os.Looper
import android.os.ParcelFileDescriptor
import android.os.StatFs
import android.provider.DocumentsContract
import android.util.Log
import android.system.ErrnoException
import android.system.Os
import android.system.OsConstants
import org.json.JSONArray
import org.json.JSONObject
import java.io.File
import java.util.concurrent.atomic.AtomicInteger
import java.util.concurrent.atomic.AtomicReference

/**
 * Открытый SAF-документ для прямой zero-temp-copy записи видео в папку или на USB OTG (`VD15`).
 */
data class OpenedSafDocument(
    val docUri: Uri,
    val pfd: ParcelFileDescriptor,
)

/**
 * Платформенный мост Android SAF и съёмных томов USB OTG (`ACTION_OPEN_DOCUMENT_TREE`,
 * постоянные разрешения, проверка UUID/состояния монтирования и `StatFs`/`fstatvfs`).
 */
class SafStorageBridge(private val context: Context) {
    /** Осмотр каталога (права, том, место) — отдельный класс, чтобы мост не раздувался. */
    private val treeInspector = SafTreeInspector(context)

    /** Сколько отпусканий постоянных прав закончилось ошибкой (см. [releasePersistedGrant]). */
    private val releaseFailures = AtomicInteger(0)

    class UsbDisconnectedException(message: String) : RuntimeException(message)
    class SafUnavailableException(message: String) : RuntimeException(message)

    /**
     * Открывает системный пикер. Одновременно открыт не больше одного: Rust-брокер второй запрос не шлёт, а если
     * он всё же пришёл (состояния разошлись), второй экран не открывается — НОВЫЙ запрос получает явный отказ, а
     * открытый (старый) не трогается: его закроет ответ пикера, возврат Activity или страховочный таймер.
     */
    fun openDirectoryPicker(
        activity: Activity,
        requestId: Long,
        initialTreeUri: String?,
        expectRemovableUsb: Boolean,
    ) {
        // Intent строится до занятия «пикер открыт»: сбой здесь не может оставить пикер занятым навсегда.
        val intent = Intent(Intent.ACTION_OPEN_DOCUMENT_TREE).apply {
            addFlags(
                Intent.FLAG_GRANT_READ_URI_PERMISSION or
                    Intent.FLAG_GRANT_WRITE_URI_PERMISSION or
                    Intent.FLAG_GRANT_PERSISTABLE_URI_PERMISSION or
                    Intent.FLAG_GRANT_PREFIX_URI_PERMISSION,
            )
            initialDocumentUri(initialTreeUri)?.let { putExtra(DocumentsContract.EXTRA_INITIAL_URI, it) }
        }
        val session = SafPickSession(requestId, expectRemovableUsb)
        if (!pendingPick.compareAndSet(null, session)) {
            val open = pendingPick.get()
            Log.w(
                LOG_TAG,
                "SAF: пикер уже открыт (запрос ${open?.requestId}, фаза ${open?.phase()}), " +
                    "новый запрос $requestId отклонён; открытый не тронут",
            )
            reportUnavailable(requestId, "системный выбор папки уже открыт")
            return
        }
        schedulePickerAbandon(session)
        try {
            activity.startActivityForResult(intent, ShellPlatform.SAF_TREE_PICKER_REQUEST)
        } catch (error: Throwable) {
            finishPick(session, OUTCOME_UNAVAILABLE, null, null, false, error.message ?: error.toString())
        }
    }

    /**
     * Ответ пикера (главный поток). Проверка каталога — запросы к провайдеру и `StatFs` — уходит с главного потока на
     * [pickWorker] под таймером [PROBE_TIMEOUT_MS]; итог возвращается в Rust тем же мостом `nativeSafDirectoryPicked`.
     * Запрос считается открытым, пока итог не отдан в Rust: так Rust и Kotlin одинаково видят «пикер занят».
     */
    fun handleActivityResult(resultCode: Int, data: Intent?) {
        val session = pendingPick.get()
        if (session == null) {
            // Процесс пересоздан, пока пикер был открыт (номер запроса жил в памяти погибшего процесса), или запрос
            // уже брошен по таймеру. Каталог не принимаем и права не берём; Rust посчитает ответ «сиротой».
            Log.w(LOG_TAG, "SAF: ответ пикера без открытого запроса (resultCode=$resultCode)")
            reportUnavailable(ORPHAN_REQUEST_ID, "ответ системного пикера пришёл без открытого запроса")
            return
        }
        val treeUri = data?.data
        if (resultCode != Activity.RESULT_OK || treeUri == null) {
            // Отмена закрывает только ждущий запрос: «лишний» второй ответ не должен закрыть запрос, который уже
            // проверяется или принят (иначе принятое право осталось бы взятым, а Rust узнал бы про отмену).
            if (session.abandonIfWaiting()) {
                reportWon(session, OUTCOME_CANCELLED, null, null, false, null)
            } else {
                Log.w(LOG_TAG, "SAF: отмена для запроса ${session.requestId} в фазе ${session.phase()} игнорируется")
            }
            return
        }
        val grantedFlags = data.flags and (Intent.FLAG_GRANT_READ_URI_PERMISSION or Intent.FLAG_GRANT_WRITE_URI_PERMISSION)
        val takeFlags = if (grantedFlags == 0) {
            Intent.FLAG_GRANT_READ_URI_PERMISSION or Intent.FLAG_GRANT_WRITE_URI_PERMISSION
        } else {
            grantedFlags
        }
        if (!session.beginProbing()) {
            // Запрос закрыли между чтением и переходом (страховочный таймер): итог в Rust уже отдан им.
            Log.w(LOG_TAG, "SAF: ответ пикера для запроса ${session.requestId} опоздал (фаза ${session.phase()}), игнорируется")
            return
        }
        cancelTimeout(session.pickerTimeout)
        scheduleProbeTimeout(session)
        try {
            pickWorker.execute { acceptPickedTree(session, treeUri, takeFlags) }
        } catch (error: Throwable) {
            finishPick(session, OUTCOME_UNAVAILABLE, null, null, false, "проверка папки не запущена: ${error.message ?: error}")
        }
    }

    /**
     * `MainActivity.onPause`: пока пикер открыт, Activity закономерно уходит на паузу. Запоминаем это, чтобы по
     * `onResume` отличить «пикер закрыт, ответа нет» от «пикер ещё запускается» ([abandonPickerIfStillWaiting]).
     */
    fun noteActivityPaused() {
        pendingPick.get()?.markActivityLeft()
    }

    /**
     * `MainActivity.onResume` (главный поток): Activity вернулась на экран. Android доставляет `onActivityResult`
     * ДО `onResume`, поэтому запрос, который всё ещё ждёт пикер после ухода Activity на паузу, не получит ответа
     * никогда (Activity пересоздали под пикером, пикер убит системой…). Такой запрос закрывается ОБЫЧНЫМ путём —
     * итог «пикер недоступен» с НАСТОЯЩИМ номером запроса, — иначе процесс-статичное состояние отвечало бы
     * «занято» на каждый следующий тап, а Rust не узнал бы, что запрос закрыт.
     *
     * Ограничение: если Activity успела приостановиться и возобновиться по постороннему поводу (диалог
     * разрешения) ДО того, как пикер реально открылся, запрос будет закрыт преждевременно; Rust это переживает
     * (итог «недоступно» → можно нажать ещё раз), поэтому такой случай не усложняется.
     */
    fun abandonPickerIfStillWaiting() {
        val session = pendingPick.get() ?: return
        if (!session.abandonIfActivityLeft()) return
        Log.w(LOG_TAG, "SAF: Activity вернулась, а ответа пикера нет — запрос ${session.requestId} закрыт")
        reportClosedByAbandon(session, "системный выбор папки закрыт без ответа (Activity вернулась)")
    }

    /**
     * Рабочий поток проверки. Порядок строго такой: осмотр каталога на временном праве пикера (и на съёмность, если
     * цель — USB OTG) → отказ без взятия права → либо [SafPickSession.commit] и ТОЛЬКО ПОТОМ постоянное право.
     * Поздняя проба, которую уже закрыл таймер, `commit` не пройдёт и права не возьмёт. Права прочих каталогов здесь
     * НЕ отпускаются: это решает Rust (`releasePersistedGrant`) по каждому каталогу отдельно.
     */
    private fun acceptPickedTree(session: SafPickSession, treeUri: Uri, takeFlags: Int) {
        if (session.phase() != SafPickPhase.PROBING) {
            // Запрос уже закрыт (сторож пробы), а задачу перенесли на свежий поток: осматривать нечего и некому.
            Log.w(LOG_TAG, "SAF: проба запроса ${session.requestId} не запущена, фаза ${session.phase()}")
            return
        }
        try {
            val probe = treeInspector.inspect(treeUri.toString(), session.expectRemovableUsb, SafGrantCheck.PICKER_RESULT)
            if (probe.status != "ready") {
                // Причина отказа уходит в Rust кодом исхода (тип), проза — только для журнала оболочки.
                finishPick(session, rejectionOutcomeOf(probe), null, null, false, probe.reason ?: "выбранная папка не принята")
                return
            }
            if (!session.commit()) {
                Log.w(LOG_TAG, "SAF: проба запроса ${session.requestId} закончилась после закрытия — право не берём")
                return
            }
            takePersistedGrantAndFinish(session, treeUri, takeFlags, probe)
        } catch (error: Throwable) {
            // Каталог выбран, но осмотр упал: это отказ каталогу, а не «пикер недоступен».
            finishPick(session, OUTCOME_REJECTED_PROBE_FAILED, null, null, false, error.message ?: error.toString())
        }
    }

    /**
     * Берёт постоянное право принятого ([SafPickPhase.COMMITTED]) каталога и отдаёт `SELECTED`. Если взятие упало, право
     * не должно остаться висеть: каталог не вернулся в Rust, отпустить его будет некому. Исключение — каталог, право
     * на который было ещё ДО этого выбора (текущее место записи): его трогать нельзя.
     */
    private fun takePersistedGrantAndFinish(session: SafPickSession, treeUri: Uri, takeFlags: Int, probe: SafTreeProbe) {
        val wasPersistedBefore = try {
            isGrantPersisted(treeUri)
        } catch (error: Throwable) {
            Log.w(LOG_TAG, "SAF: не удалось узнать, было ли право на $treeUri до выбора: ${error.message ?: error}")
            true // не знаем — считаем, что было: чужое право не отпускаем
        }
        try {
            context.contentResolver.takePersistableUriPermission(treeUri, takeFlags)
        } catch (error: Throwable) {
            if (!wasPersistedBefore) releaseGrantBestEffort(treeUri)
            finishPick(session, OUTCOME_REJECTED_PROBE_FAILED, null, null, false, error.message ?: error.toString())
            return
        }
        val reported = finishPick(session, OUTCOME_SELECTED, treeUri.toString(), probe.label, probe.isRemovableUsb, null)
        if (!reported) {
            // Запрос закрыли чужим путём, пока брали право: Rust про этот каталог не знает и не отпустит его сам.
            Log.w(LOG_TAG, "SAF: право на $treeUri взято, но запрос ${session.requestId} уже закрыт — отпускаем")
            if (!wasPersistedBefore) releaseGrantBestEffort(treeUri)
        }
    }

    /**
     * Код отказа выбранному каталогу по итогу проверки. Строки статуса (`volume_disconnected`, `not_directory`, …)
     * не меняются: их читают и проверка места, и открытие файла записи; несъёмный том помечен отдельным флагом,
     * потому что его статус совпадает с отключённым USB.
     */
    private fun rejectionOutcomeOf(probe: SafTreeProbe): Int = when {
        probe.notRemovableUsb -> OUTCOME_REJECTED_NOT_REMOVABLE_USB
        probe.status == "volume_disconnected" -> OUTCOME_REJECTED_VOLUME_NOT_MOUNTED
        probe.status == "not_directory" || probe.status == "permission_missing" -> OUTCOME_REJECTED_NOT_WRITABLE
        else -> OUTCOME_REJECTED_PROBE_FAILED
    }

    /**
     * Отпускает постоянное право РОВНО этого каталога (`ShellPlatform.releaseSafGrant`, решает Rust: каталог перестал
     * быть местом записи, отклонён или его никто не принял). Выполняется на том же единственном рабочем потоке, что
     * и взятие прав, — отпускание не пересечётся с взятием. Зависшая проба не блокирует очередь навсегда
     * ([SafWorker.replaceAfterHang]): отпускание ждёт не дольше [PROBE_TIMEOUT_MS].
     *
     * Асинхронно: вызывающий поток не ждёт. Сбой не глотается — журнал, счётчик [releaseFailureCount] и
     * [onFailure] (оболочка превращает его в `PlatformCommandFailed`). Нет сохранённого права — не ошибка (no-op).
     */
    fun releasePersistedGrant(treeUri: String, onFailure: (Throwable) -> Unit) {
        try {
            pickWorker.execute {
                try {
                    releasePersistedGrantNow(treeUri)
                } catch (error: Throwable) {
                    onFailure(recordReleaseFailure(treeUri, error))
                }
            }
        } catch (error: Throwable) {
            onFailure(recordReleaseFailure(treeUri, error))
        }
    }

    /** Сколько отпусканий прав завершилось ошибкой за жизнь процесса (для диагностики и проверки в тестах). */
    fun releaseFailureCount(): Int = releaseFailures.get()

    /** Логирует и считает сбой отпускания; возвращает исключение с понятным текстом для отчёта об отказе команды. */
    private fun recordReleaseFailure(treeUri: String, error: Throwable): Throwable {
        releaseFailures.incrementAndGet()
        Log.w(LOG_TAG, "SAF: не удалось отпустить право $treeUri: ${error.message ?: error}")
        return IllegalStateException("не удалось отпустить SAF-право $treeUri: ${error.message ?: error}", error)
    }

    /** Отпускает право и логирует сбой, не пробрасывая его (очистка после неудачного взятия права). */
    private fun releaseGrantBestEffort(treeUri: Uri) {
        try {
            releasePersistedGrantNow(treeUri.toString())
        } catch (error: Throwable) {
            recordReleaseFailure(treeUri.toString(), error)
        }
    }

    /** Само отпускание (рабочий поток). Бросает при ошибке платформы; отсутствие права — no-op. */
    private fun releasePersistedGrantNow(treeUriText: String) {
        require(treeUriText.isNotBlank()) { "пустой SAF URI" }
        val treeUri = Uri.parse(treeUriText)
        val resolver = context.contentResolver
        val permission = resolver.persistedUriPermissions.firstOrNull { it.uri == treeUri }
        if (permission == null) {
            Log.i(LOG_TAG, "SAF: постоянного права на $treeUriText нет, отпускать нечего")
            return
        }
        // Флаги — ровно те, что сохранены: платформа требует освободить то, что было взято.
        var modeFlags = 0
        if (permission.isReadPermission) modeFlags = modeFlags or Intent.FLAG_GRANT_READ_URI_PERMISSION
        if (permission.isWritePermission) modeFlags = modeFlags or Intent.FLAG_GRANT_WRITE_URI_PERMISSION
        resolver.releasePersistableUriPermission(treeUri, modeFlags)
        Log.i(LOG_TAG, "SAF: постоянное право отпущено: $treeUriText")
    }

    private fun isGrantPersisted(treeUri: Uri): Boolean =
        context.contentResolver.persistedUriPermissions.any { it.uri == treeUri }

    /**
     * Закрывает запрос и отдаёт итог в Rust — ровно один раз: итог шлёт только тот, чей переход в
     * [SafPickPhase.CLOSED] удался. Проигравший (запрос уже закрыт таймером или другим путём) ничего в Rust не шлёт.
     * Возвращает, победил ли этот вызов.
     */
    private fun finishPick(
        session: SafPickSession,
        outcome: Int,
        treeUri: String?,
        label: String?,
        isRemovableUsb: Boolean,
        reason: String?,
    ): Boolean {
        if (!session.close()) {
            Log.w(LOG_TAG, "SAF: запрос ${session.requestId} уже закрыт, итог $outcome отброшен ($reason)")
            return false
        }
        reportWon(session, outcome, treeUri, label, isRemovableUsb, reason)
        return true
    }

    /**
     * Запрос уже переведён в [SafPickPhase.CLOSED] этим вызовом (победитель — вызывающий): снимает таймеры,
     * освобождает «пикер занят» и отдаёт НАСТОЯЩИЙ номер запроса с итогом в Rust. Звать только победителю перехода.
     */
    private fun reportWon(
        session: SafPickSession,
        outcome: Int,
        treeUri: String?,
        label: String?,
        isRemovableUsb: Boolean,
        reason: String?,
    ) {
        cancelTimeout(session.pickerTimeout)
        cancelTimeout(session.probeTimeout)
        // Сначала освобождаем «пикер занят», потом сообщаем: ответ Rust может сразу открыть следующий запрос.
        pendingPick.compareAndSet(session, null)
        ShellBridge.nativeSafDirectoryPicked(session.requestId, outcome, treeUri, label, isRemovableUsb, reason)
    }

    /** Брошенный запрос (таймер, возврат Activity): итог «недоступно» с настоящим номером; победитель — вызывающий. */
    private fun reportClosedByAbandon(session: SafPickSession, reason: String) =
        reportWon(session, OUTCOME_UNAVAILABLE, null, null, false, reason)

    /** Страховка: пикер ждёт ответа дольше [PICKER_ABANDON_TIMEOUT_MS] — запрос закрывается как «недоступно». */
    private fun schedulePickerAbandon(session: SafPickSession) {
        val timeout = Runnable {
            if (!session.abandonIfWaiting()) return@Runnable
            Log.w(LOG_TAG, "SAF: пикер ${session.requestId} без ответа $PICKER_ABANDON_TIMEOUT_MS мс — запрос брошен")
            reportClosedByAbandon(session, "системный выбор папки не ответил за ${PICKER_ABANDON_TIMEOUT_MS / 1000} с")
        }
        session.pickerTimeout = timeout
        mainHandler.postDelayed(timeout, PICKER_ABANDON_TIMEOUT_MS)
    }

    /**
     * Сторож пробы: зависший провайдер документов не должен держать запрос вечно. По истечении
     * [PROBE_TIMEOUT_MS] запрос закрывается («недоступно»), зависший рабочий поток бросается и заменяется новым —
     * следующие пробы и отпускания прав не встанут в очередь за ним. Принятый ([SafPickPhase.COMMITTED]) запрос
     * сторож не трогает: он уже берёт право.
     */
    private fun scheduleProbeTimeout(session: SafPickSession) {
        val timeout = Runnable {
            if (!session.abandonIfProbing()) return@Runnable
            val moved = pickWorker.replaceAfterHang()
            Log.w(
                LOG_TAG,
                "SAF: проба запроса ${session.requestId} не уложилась в $PROBE_TIMEOUT_MS мс — запрос брошен, " +
                    "рабочий поток заменён (задач перенесено: $moved)",
            )
            reportClosedByAbandon(session, "проверка выбранной папки не завершилась за ${PROBE_TIMEOUT_MS / 1000} с")
        }
        session.probeTimeout = timeout
        mainHandler.postDelayed(timeout, PROBE_TIMEOUT_MS)
    }

    private fun cancelTimeout(timeout: Runnable?) {
        if (timeout != null) mainHandler.removeCallbacks(timeout)
    }

    private fun reportUnavailable(requestId: Long, reason: String) {
        ShellBridge.nativeSafDirectoryPicked(requestId, OUTCOME_UNAVAILABLE, null, null, false, reason)
    }

    /** Документ-корень каталога для `EXTRA_INITIAL_URI`; негодный URI — пикер откроется в своём месте по умолчанию. */
    private fun initialDocumentUri(initialTreeUri: String?): Uri? {
        if (initialTreeUri.isNullOrBlank()) return null
        return try {
            val uri = Uri.parse(initialTreeUri)
            DocumentsContract.buildDocumentUriUsingTree(uri, DocumentsContract.getTreeDocumentId(uri))
        } catch (error: RuntimeException) {
            Log.w(LOG_TAG, "SAF: начальная папка пикера не разобрана: ${error.message ?: error}")
            null
        }
    }

    fun inspectDirectoryTreeJson(treeUriStr: String, expectRemovableUsb: Boolean): String {
        val probe = treeInspector.inspect(treeUriStr, expectRemovableUsb, SafGrantCheck.PERSISTED)
        return JSONObject()
            .put("status", probe.status)
            .put("label", probe.label)
            .put("is_removable_usb", probe.isRemovableUsb)
            .put("free_bytes", probe.freeBytes)
            .put("total_bytes", probe.totalBytes)
            .put("reason", probe.reason ?: JSONObject.NULL)
            .toString()
    }

    fun listPersistedTreesJson(): String {
        val arr = JSONArray()
        for (perm in context.contentResolver.persistedUriPermissions) {
            arr.put(
                JSONObject()
                    .put("tree_uri", perm.uri.toString())
                    .put("can_read", perm.isReadPermission)
                    .put("can_write", perm.isWritePermission),
            )
        }
        return arr.toString()
    }

    fun querySpaceForTarget(
        targetMode: Int,
        filePath: String,
        safTreeUri: String,
        safRemovableUsb: Boolean,
        resolveLocalFile: (String) -> File,
    ): Long {
        if (targetMode == TARGET_MODE_SAF_TREE) {
            val probe = treeInspector.inspect(safTreeUri, safRemovableUsb, SafGrantCheck.PERSISTED)
            return when (probe.status) {
                "ready" -> probe.freeBytes
                "volume_disconnected" -> throw UsbDisconnectedException(probe.reason ?: "USB OTG отключён")
                else -> throw SafUnavailableException(probe.reason ?: "папка SAF недоступна")
            }
        }
        val dir = if (targetMode == TARGET_MODE_MEDIA_STORE) {
            Environment.getExternalStoragePublicDirectory(Environment.DIRECTORY_DCIM)
        } else {
            val f = resolveLocalFile(filePath)
            f.parentFile ?: Environment.getExternalStoragePublicDirectory(Environment.DIRECTORY_DCIM)
        }
        if (!dir.exists()) dir.mkdirs()
        return StatFs(dir.absolutePath).availableBytes
    }

    fun openSafDocumentForWrite(
        treeUriStr: String,
        displayName: String,
        mimeType: String,
        expectRemovableUsb: Boolean,
    ): OpenedSafDocument {
        val probe = treeInspector.inspect(treeUriStr, expectRemovableUsb, SafGrantCheck.PERSISTED)
        if (probe.status != "ready") {
            if (probe.status == "volume_disconnected" || expectRemovableUsb) {
                throw UsbDisconnectedException(probe.reason ?: "USB OTG накопитель недоступен")
            }
            throw SafUnavailableException(probe.reason ?: "папка SAF недоступна")
        }
        val treeUri = Uri.parse(treeUriStr)
        val resolver = context.contentResolver
        val parentDocUri = DocumentsContract.buildDocumentUriUsingTree(
            treeUri,
            DocumentsContract.getTreeDocumentId(treeUri),
        )
        val docUri = DocumentsContract.createDocument(resolver, parentDocUri, mimeType, displayName)
            ?: throw SafUnavailableException("DocumentsContract.createDocument вернул null для $displayName")
        val pfd = try {
            resolver.openFileDescriptor(docUri, "rw")
                ?: throw SafUnavailableException("openFileDescriptor(rw) вернул null для $docUri")
        } catch (error: Throwable) {
            deleteSafDocumentQuietly(docUri)
            throw error
        }
        return OpenedSafDocument(docUri = docUri, pfd = pfd)
    }

    fun measureSafDocumentSize(docUri: Uri): Long = try {
        context.contentResolver.openFileDescriptor(docUri, "r")?.use { fd ->
            val st = Os.fstat(fd.fileDescriptor)
            st.st_size.coerceAtLeast(fd.statSize).coerceAtLeast(0L)
        } ?: 0L
    } catch (_: Throwable) {
        0L
    }

    fun deleteSafDocumentQuietly(docUri: Uri?) {
        if (docUri == null) return
        try {
            DocumentsContract.deleteDocument(context.contentResolver, docUri)
        } catch (_: Throwable) {}
    }

    companion object {
        private const val LOG_TAG = "Fasticamera"

        /**
         * Номер «сироты»: ответ пикера без открытого запроса. Rust-брокер номеров с нуля не выдаёт
         * (`saf_storage_wire::ORPHAN_REQUEST_ID`).
         */
        const val ORPHAN_REQUEST_ID = 0L

        /**
         * Открытый запрос пикера — на весь процесс, а не на экземпляр моста: мостов два (`ShellPlatform` и видео),
         * а Activity может пересоздаться, пока пикер открыт. Так же живёт и Rust-брокер — одна жизнь у обоих.
         */
        private val pendingPick = AtomicReference<SafPickSession?>(null)

        /** Единственный рабочий поток SAF (пробы и отпускание прав); при зависании провайдера заменяется. */
        private val pickWorker = SafWorker()

        /** Главный поток: на нём живут таймеры-сторожа запроса пикера. */
        private val mainHandler = Handler(Looper.getMainLooper())

        /**
         * Сколько проверка выбранной папки может идти до отказа «недоступно», мс. Проверка — запросы к провайдеру
         * документов и `StatFs`; у исправного провайдера это доли секунды, у USB OTG при «просыпании» — единицы секунд.
         * 20 с — с запасом на медленный накопитель, но не «навсегда».
         */
        const val PROBE_TIMEOUT_MS = 20_000L

        /**
         * Сколько системный пикер может ждать ответа, прежде чем запрос будет брошен, мс. Страховка на случай, когда
         * ни ответа, ни возврата Activity не было: пользователь может долго выбирать папку, поэтому 10 минут.
         * Основной путь закрытия брошенного пикера — [abandonPickerIfStillWaiting] по `onResume`.
         */
        const val PICKER_ABANDON_TIMEOUT_MS = 10L * 60L * 1000L

        const val TARGET_MODE_MEDIA_STORE = 0
        const val TARGET_MODE_FILE_PATH = 1
        const val TARGET_MODE_SAF_TREE = 2

        const val OUTCOME_SELECTED = 1
        const val OUTCOME_CANCELLED = 2
        const val OUTCOME_UNAVAILABLE = 3

        // Отказы выбранному каталогу (контракт с `saf_storage_wire.rs`: `OUTCOME_REJECTED_*`).
        const val OUTCOME_REJECTED_NOT_REMOVABLE_USB = 4
        const val OUTCOME_REJECTED_VOLUME_NOT_MOUNTED = 5
        const val OUTCOME_REJECTED_NOT_WRITABLE = 6
        const val OUTCOME_REJECTED_PROBE_FAILED = 7

        fun isDisconnectIoError(error: Throwable?): Boolean {
            var cur = error
            while (cur != null) {
                if (cur is ErrnoException) {
                    if (cur.errno == OsConstants.EIO ||
                        cur.errno == OsConstants.ENODEV ||
                        cur.errno == OsConstants.ENXIO ||
                        cur.errno == OsConstants.ESTALE ||
                        cur.errno == OsConstants.EROFS ||
                        cur.errno == OsConstants.EBADF
                    ) {
                        return true
                    }
                }
                val msg = cur.message.orEmpty()
                if (msg.contains("ENODEV", ignoreCase = true) ||
                    msg.contains("No such device", ignoreCase = true) ||
                    msg.contains("I/O error", ignoreCase = true) ||
                    msg.contains("ESTALE", ignoreCase = true) ||
                    msg.contains("Broken pipe", ignoreCase = true) ||
                    msg.contains("Read-only file system", ignoreCase = true)
                ) {
                    return true
                }
                cur = cur.cause
            }
            return false
        }
    }
}
