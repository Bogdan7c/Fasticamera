package dev.fasticamera

import android.content.ContentResolver
import android.content.ContentValues
import android.net.Uri
import android.provider.MediaStore
import android.util.Log

/**
 * Публикация видеозаписи в MediaStore с сохранением MIME контейнера.
 *
 * Когда запись выходит из `IS_PENDING = 1`, сканер MediaProvider заново читает файл и для видео берёт MIME
 * из `MediaMetadataRetriever` (у ISO-BMFF это `video/mp4`, в том числе у QuickTime `.mov`). Поэтому тип,
 * поставленный при `insert`, после публикации теряется: файл `.mov` оказывается с `video/mp4`.
 * Здесь после снятия `IS_PENDING` тип контейнера (его задаёт Rust по `ContainerFormat`) выставляется заново.
 */
internal object VideoMediaStoreMime {
    private const val TAG = "VideoMediaStoreMime"

    /**
     * Снимает `IS_PENDING` и затем возвращает строке MIME контейнера.
     * [containerMime] == null — тип не задавали, остаётся то, что выставил сканер.
     * Отказ второго обновления не роняет запись (файл уже сохранён), но пишется в лог.
     */
    fun publishWithContainerMime(resolver: ContentResolver, uri: Uri, containerMime: String?) {
        val publish = ContentValues().apply { put(MediaStore.Video.Media.IS_PENDING, 0) }
        resolver.update(uri, publish, null, null)
        if (containerMime.isNullOrBlank()) {
            return
        }
        val restoreMime = ContentValues().apply { put(MediaStore.Video.Media.MIME_TYPE, containerMime) }
        val updatedRows = try {
            resolver.update(uri, restoreMime, null, null)
        } catch (error: RuntimeException) {
            Log.w(TAG, "не удалось вернуть MIME $containerMime для $uri", error)
            return
        }
        if (updatedRows != 1) {
            Log.w(TAG, "MIME $containerMime для $uri: обновлено строк $updatedRows вместо 1")
        }
    }
}
