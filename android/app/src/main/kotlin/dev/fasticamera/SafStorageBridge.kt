package dev.fasticamera

import android.app.Activity
import android.content.Context
import android.content.Intent
import android.net.Uri
import android.os.Environment
import android.os.ParcelFileDescriptor
import android.os.StatFs
import android.os.storage.StorageManager
import android.os.storage.StorageVolume
import android.provider.DocumentsContract
import android.system.ErrnoException
import android.system.Os
import android.system.OsConstants
import org.json.JSONArray
import org.json.JSONObject
import java.io.File
import java.util.concurrent.atomic.AtomicLong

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
    private val storageManager: StorageManager? = context.getSystemService(StorageManager::class.java)
    private val pendingRequestId = AtomicLong(0L)

    class UsbDisconnectedException(message: String) : RuntimeException(message)
    class SafUnavailableException(message: String) : RuntimeException(message)

    fun openDirectoryPicker(activity: Activity, requestId: Long, initialTreeUri: String?) {
        pendingRequestId.set(requestId)
        val intent = Intent(Intent.ACTION_OPEN_DOCUMENT_TREE).apply {
            addFlags(
                Intent.FLAG_GRANT_READ_URI_PERMISSION or
                    Intent.FLAG_GRANT_WRITE_URI_PERMISSION or
                    Intent.FLAG_GRANT_PERSISTABLE_URI_PERMISSION or
                    Intent.FLAG_GRANT_PREFIX_URI_PERMISSION,
            )
            if (!initialTreeUri.isNullOrBlank()) {
                runCatching {
                    val uri = Uri.parse(initialTreeUri)
                    val docUri = DocumentsContract.buildDocumentUriUsingTree(
                        uri,
                        DocumentsContract.getTreeDocumentId(uri),
                    )
                    putExtra(DocumentsContract.EXTRA_INITIAL_URI, docUri)
                }
            }
        }
        try {
            activity.startActivityForResult(intent, ShellPlatform.SAF_TREE_PICKER_REQUEST)
        } catch (error: Throwable) {
            val id = pendingRequestId.getAndSet(0L)
            if (id > 0L) {
                ShellBridge.nativeSafDirectoryPicked(
                    id,
                    OUTCOME_UNAVAILABLE,
                    null,
                    null,
                    false,
                    error.message ?: error.toString(),
                )
            }
        }
    }

    fun handleActivityResult(resultCode: Int, data: Intent?) {
        val requestId = pendingRequestId.getAndSet(0L)
        if (requestId <= 0L) return

        if (resultCode != Activity.RESULT_OK || data?.data == null) {
            ShellBridge.nativeSafDirectoryPicked(requestId, OUTCOME_CANCELLED, null, null, false, null)
            return
        }
        val uri = data.data!!
        val takeFlags = (data.flags and (Intent.FLAG_GRANT_READ_URI_PERMISSION or Intent.FLAG_GRANT_WRITE_URI_PERMISSION))
            .let { if (it == 0) Intent.FLAG_GRANT_READ_URI_PERMISSION or Intent.FLAG_GRANT_WRITE_URI_PERMISSION else it }
        try {
            context.contentResolver.takePersistableUriPermission(uri, takeFlags)
            val probe = inspectTreeInternal(uri.toString(), expectRemovableUsb = false)
            if (probe.status != "ready") {
                ShellBridge.nativeSafDirectoryPicked(
                    requestId,
                    OUTCOME_UNAVAILABLE,
                    null,
                    null,
                    false,
                    probe.reason ?: "выбранная папка недоступна для записи",
                )
                return
            }
            ShellBridge.nativeSafDirectoryPicked(
                requestId,
                OUTCOME_SELECTED,
                uri.toString(),
                probe.label,
                probe.isRemovableUsb,
                null,
            )
        } catch (error: Throwable) {
            ShellBridge.nativeSafDirectoryPicked(
                requestId,
                OUTCOME_UNAVAILABLE,
                null,
                null,
                false,
                error.message ?: error.toString(),
            )
        }
    }

    fun inspectDirectoryTreeJson(treeUriStr: String, expectRemovableUsb: Boolean): String {
        val probe = inspectTreeInternal(treeUriStr, expectRemovableUsb)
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
            val probe = inspectTreeInternal(safTreeUri, safRemovableUsb)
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
        val probe = inspectTreeInternal(treeUriStr, expectRemovableUsb)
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

    private data class TreeProbeInternal(
        val status: String,
        val label: String,
        val isRemovableUsb: Boolean,
        val freeBytes: Long,
        val totalBytes: Long,
        val reason: String?,
    )

    private fun inspectTreeInternal(treeUriStr: String, expectRemovableUsb: Boolean): TreeProbeInternal {
        val treeUri = runCatching { Uri.parse(treeUriStr) }.getOrNull()
        if (treeUri == null || treeUriStr.isBlank()) {
            return TreeProbeInternal("unavailable", "", expectRemovableUsb, 0L, 0L, "пустой SAF URI")
        }
        val resolver = context.contentResolver
        val hasPerm = resolver.persistedUriPermissions.any { perm ->
            perm.uri == treeUri && perm.isReadPermission && perm.isWritePermission
        }
        if (!hasPerm) {
            return TreeProbeInternal(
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
            return TreeProbeInternal("not_directory", "", expectRemovableUsb, 0L, 0L, "некорректный tree URI")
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
                return TreeProbeInternal(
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
            return TreeProbeInternal(
                status = "volume_disconnected",
                label = label,
                isRemovableUsb = false,
                freeBytes = 0L,
                totalBytes = 0L,
                reason = "выбранный том '$volumeId' не является съёмным USB-накопителем",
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
            val status = if (expectRemovableUsb || isRemovable || isDisconnectIoError(error)) {
                "volume_disconnected"
            } else {
                "unavailable"
            }
            return TreeProbeInternal(status, label, isRemovable, 0L, 0L, error.message ?: error.toString())
        }

        if (!accessible) {
            return TreeProbeInternal(
                status = if (expectRemovableUsb || isRemovable) "volume_disconnected" else "not_directory",
                label = label,
                isRemovableUsb = isRemovable,
                freeBytes = 0L,
                totalBytes = 0L,
                reason = "каталог SAF недоступен для чтения",
            )
        }
        if (docMime != null && docMime != DocumentsContract.Document.MIME_TYPE_DIR) {
            return TreeProbeInternal("not_directory", label, isRemovable, 0L, 0L, "URI указывает не на каталог ($docMime)")
        }
        if ((docFlags and DocumentsContract.Document.FLAG_DIR_SUPPORTS_CREATE) == 0) {
            return TreeProbeInternal("not_directory", label, isRemovable, 0L, 0L, "в каталоге запрещено создание файлов")
        }
        if (!docName.isNullOrBlank() && label.isBlank()) {
            label = docName!!
        }

        val (freeBytes, totalBytes) = queryVolumeBytes(volumeId, matchedVolume, docUri)
        if (freeBytes < 0L) {
            return TreeProbeInternal(
                status = if (expectRemovableUsb || isRemovable) "volume_disconnected" else "unavailable",
                label = label,
                isRemovableUsb = isRemovable,
                freeBytes = 0L,
                totalBytes = 0L,
                reason = "не удалось определить свободное место на томе '$volumeId'",
            )
        }
        return TreeProbeInternal("ready", label, isRemovable, freeBytes, totalBytes, null)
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

    companion object {
        const val TARGET_MODE_MEDIA_STORE = 0
        const val TARGET_MODE_FILE_PATH = 1
        const val TARGET_MODE_SAF_TREE = 2

        const val OUTCOME_SELECTED = 1
        const val OUTCOME_CANCELLED = 2
        const val OUTCOME_UNAVAILABLE = 3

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
