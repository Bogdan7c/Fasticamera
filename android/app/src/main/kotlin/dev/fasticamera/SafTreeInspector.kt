package dev.fasticamera

import android.content.Context
import android.net.Uri
import android.os.Environment
import android.os.StatFs
import android.os.storage.StorageManager
import android.os.storage.StorageVolume
import android.provider.DocumentsContract
import android.system.Os

/** Как проверять право доступа при осмотре каталога. */
internal enum class SafGrantCheck {
    /** Каталог из настроек: нужно сохранённое постоянное право на чтение и запись. */
    PERSISTED,

    /** Только что выбранный в пикере каталог: действует временное право из ответа пикера, постоянного ещё нет. */
    PICKER_RESULT,
}

internal data class SafTreeProbe(
    val status: String,
    val label: String,
    val isRemovableUsb: Boolean,
    val freeBytes: Long,
    val totalBytes: Long,
    val reason: String?,
    /** Ждали съёмный USB OTG, а том несъёмный (статус при этом `volume_disconnected`, как у отключённого USB). */
    val notRemovableUsb: Boolean = false,
)

/**
 * Осмотр SAF-каталога: есть ли право, на каком томе лежит, примонтирован ли он, каталог ли это, можно ли создавать
 * файлы, сколько места. Только чтение платформы; решений о правах здесь нет (их берёт [SafStorageBridge]).
 */
internal class SafTreeInspector(private val context: Context) {
    private val storageManager: StorageManager? = context.getSystemService(StorageManager::class.java)

    fun inspect(
        treeUriStr: String,
        expectRemovableUsb: Boolean,
        grantCheck: SafGrantCheck,
    ): SafTreeProbe {
        val treeUri = runCatching { Uri.parse(treeUriStr) }.getOrNull()
        if (treeUri == null || treeUriStr.isBlank()) {
            return SafTreeProbe("unavailable", "", expectRemovableUsb, 0L, 0L, "пустой SAF URI")
        }
        val resolver = context.contentResolver
        // У только что выбранного каталога постоянного права ещё нет: доступ проверит сам запрос к провайдеру
        // (без временного права он упадёт `SecurityException` → «недоступна»).
        val hasPerm = grantCheck == SafGrantCheck.PICKER_RESULT || resolver.persistedUriPermissions.any { perm ->
            perm.uri == treeUri && perm.isReadPermission && perm.isWritePermission
        }
        if (!hasPerm) {
            return SafTreeProbe(
                status = if (expectRemovableUsb) "volume_disconnected" else "permission_missing",
                label = "",
                isRemovableUsb = expectRemovableUsb,
                freeBytes = 0L,
                totalBytes = 0L,
                reason = "нет сохранённого разрешения SAF на чтение/запись для $treeUriStr",
            )
        }

        val docId = runCatching { DocumentsContract.getTreeDocumentId(treeUri) }.getOrNull()
        if (docId.isNullOrBlank()) {
            return SafTreeProbe("not_directory", "", expectRemovableUsb, 0L, 0L, "некорректный tree URI")
        }
        val colonIdx = docId.indexOf(':')
        val volumeId = if (colonIdx >= 0) docId.substring(0, colonIdx) else docId
        val relPath = if (colonIdx >= 0) docId.substring(colonIdx + 1) else ""

        val volumes = storageManager?.storageVolumes.orEmpty()
        var matchedVolume: StorageVolume? = null
        var isRemovable = false
        var label = if (relPath.isBlank()) volumeId else relPath.substringAfterLast('/')

        if (volumeId.equals("primary", ignoreCase = true)) {
            matchedVolume = volumes.firstOrNull { it.isPrimary }
            isRemovable = false
            val desc = matchedVolume?.getDescription(context)?.takeIf { it.isNotBlank() } ?: "Internal Storage"
            label = if (relPath.isBlank()) desc else "$desc/$relPath"
        } else if (treeUri.authority == "com.android.externalstorage.documents") {
            matchedVolume = volumes.firstOrNull { v ->
                val uuid = v.uuid
                uuid != null && uuid.equals(volumeId, ignoreCase = true)
            }
            if (matchedVolume == null || matchedVolume.state != Environment.MEDIA_MOUNTED) {
                return SafTreeProbe(
                    status = "volume_disconnected",
                    label = label,
                    isRemovableUsb = true,
                    freeBytes = 0L,
                    totalBytes = 0L,
                    reason = "том USB '$volumeId' не подключён или не смонтирован (${matchedVolume?.state ?: "absent"})",
                )
            }
            isRemovable = matchedVolume.isRemovable
            val desc = matchedVolume.getDescription(context).takeIf { it.isNotBlank() } ?: volumeId
            label = if (relPath.isBlank()) desc else "$desc/$relPath"
        }

        if (expectRemovableUsb && !isRemovable) {
            return SafTreeProbe(
                status = "volume_disconnected",
                label = label,
                isRemovableUsb = false,
                freeBytes = 0L,
                totalBytes = 0L,
                reason = "выбранный том '$volumeId' не является съёмным USB-накопителем",
                notRemovableUsb = true,
            )
        }

        val docUri = DocumentsContract.buildDocumentUriUsingTree(treeUri, docId)
        var docName: String? = null
        var docFlags = 0
        var docMime: String? = null
        var accessible = false
        try {
            resolver.query(
                docUri,
                arrayOf(
                    DocumentsContract.Document.COLUMN_DISPLAY_NAME,
                    DocumentsContract.Document.COLUMN_FLAGS,
                    DocumentsContract.Document.COLUMN_MIME_TYPE,
                ),
                null,
                null,
                null,
            )?.use { cursor ->
                if (cursor.moveToFirst()) {
                    accessible = true
                    docName = cursor.getString(0)
                    docFlags = cursor.getInt(1)
                    docMime = cursor.getString(2)
                }
            }
        } catch (error: Throwable) {
            val status = if (expectRemovableUsb || isRemovable || SafStorageBridge.isDisconnectIoError(error)) {
                "volume_disconnected"
            } else {
                "unavailable"
            }
            return SafTreeProbe(status, label, isRemovable, 0L, 0L, error.message ?: error.toString())
        }

        if (!accessible) {
            return SafTreeProbe(
                status = if (expectRemovableUsb || isRemovable) "volume_disconnected" else "not_directory",
                label = label,
                isRemovableUsb = isRemovable,
                freeBytes = 0L,
                totalBytes = 0L,
                reason = "каталог SAF недоступен для чтения",
            )
        }
        if (docMime != null && docMime != DocumentsContract.Document.MIME_TYPE_DIR) {
            return SafTreeProbe("not_directory", label, isRemovable, 0L, 0L, "URI указывает не на каталог ($docMime)")
        }
        if ((docFlags and DocumentsContract.Document.FLAG_DIR_SUPPORTS_CREATE) == 0) {
            return SafTreeProbe("not_directory", label, isRemovable, 0L, 0L, "в каталоге запрещено создание файлов")
        }
        if (!docName.isNullOrBlank() && label.isBlank()) {
            label = docName!!
        }

        val (freeBytes, totalBytes) = queryVolumeBytes(volumeId, matchedVolume, docUri)
        if (freeBytes < 0L) {
            return SafTreeProbe(
                status = if (expectRemovableUsb || isRemovable) "volume_disconnected" else "unavailable",
                label = label,
                isRemovableUsb = isRemovable,
                freeBytes = 0L,
                totalBytes = 0L,
                reason = "не удалось определить свободное место на томе '$volumeId'",
            )
        }
        return SafTreeProbe("ready", label, isRemovable, freeBytes, totalBytes, null)
    }

    private fun queryVolumeBytes(volumeId: String, volume: StorageVolume?, docUri: Uri): Pair<Long, Long> {
        val volDir = volume?.directory
        if (volDir != null && volDir.exists()) {
            runCatching {
                val stat = StatFs(volDir.absolutePath)
                return stat.availableBytes to stat.totalBytes
            }
        }
        if (volumeId.equals("primary", ignoreCase = true)) {
            runCatching {
                val stat = StatFs(Environment.getExternalStorageDirectory().absolutePath)
                return stat.availableBytes to stat.totalBytes
            }
        }
        // Запасной путь через DocumentsContract.getDocumentMetadata / fstatvfs при отсутствии directory.
        runCatching {
            val treeRootFd = context.contentResolver.openFileDescriptor(docUri, "r")
            treeRootFd?.use { pfd ->
                val vfs = Os.fstatvfs(pfd.fileDescriptor)
                return (vfs.f_bavail * vfs.f_frsize) to (vfs.f_blocks * vfs.f_frsize)
            }
        }
        return -1L to 0L
    }
}
