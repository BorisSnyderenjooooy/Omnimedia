package com.omnimedia.app

import android.app.Activity
import android.app.NativeActivity
import android.content.ClipData
import android.content.ClipboardManager
import android.content.Context
import android.content.Intent
import android.net.Uri
import android.os.Bundle
import android.view.KeyEvent
import android.view.inputmethod.InputMethodManager
import android.provider.OpenableColumns
import androidx.annotation.OptIn
import androidx.core.content.FileProvider
import androidx.documentfile.provider.DocumentFile
import android.Manifest
import android.content.ComponentName
import android.content.pm.PackageManager
import android.os.Build
import androidx.core.content.ContextCompat
import androidx.media3.common.C
import androidx.media3.common.MediaItem
import androidx.media3.common.MediaMetadata
import androidx.media3.common.Player
import androidx.media3.common.util.UnstableApi
import androidx.media3.session.MediaController
import androidx.media3.session.SessionToken
import com.google.common.util.concurrent.ListenableFuture
import java.io.File
import java.io.FileInputStream
import java.io.FileOutputStream
import org.json.JSONArray
import org.json.JSONObject

@OptIn(UnstableApi::class)
class OmniMediaActivity : NativeActivity() {

    companion object {
        init {
            try { System.loadLibrary("omnimedia") } catch (_: Throwable) {}
        }

        @JvmStatic
        external fun nativeOnSafEvent(
            eventType: String,
            kind: String,
            arg1: String,
            arg2: String,
            ok: Boolean,
        )
    }

    private val REQ_PICK_MEDIA = 4201
    private val REQ_EXPORT_FILE = 4202
    private val REQ_IMPORT_FILE = 4203
    private val REQ_PICK_FOLDER = 4204
    private val REQ_PICK_AUDIO = 4205

    private var pendingMaxHeight = 0
    private var pendingExportKind = ""
    private var pendingExportStagedPath = ""
    private var pendingImportKind = ""
    private var pendingFolderKind = ""
    private var pendingAudioPlaylist = ""

    @Volatile private var audioIsPlaying = false
    @Volatile private var audioPosSecs = 0.0
    @Volatile private var audioDurSecs = 0.0
    @Volatile private var audioEof = false

    private var controllerFuture: ListenableFuture<MediaController>? = null
    private var mediaController: MediaController? = null
    private var pendingAudioItem: MediaItem? = null

    override fun onCreate(savedInstanceState: Bundle?) {
        super.onCreate(savedInstanceState)
        MihonRuntime.initInjekt(application)
        Thread { WebAudioExtractor.warmUp(cacheDir) }.start()
        if (Build.VERSION.SDK_INT >= 33) {
            if (checkSelfPermission(Manifest.permission.POST_NOTIFICATIONS) != PackageManager.PERMISSION_GRANTED) {
                try { requestPermissions(arrayOf(Manifest.permission.POST_NOTIFICATIONS), 4299) } catch (_: Throwable) {}
            }
        }
        runOnUiThread { ensureMediaController() }
    }

    private fun ensureMediaController() {
        if (controllerFuture != null) return
        val token = SessionToken(this, ComponentName(this, MusicPlaybackService::class.java))
        val future = MediaController.Builder(this, token).buildAsync()
        controllerFuture = future
        future.addListener({
            try {
                val ctrl = future.get()
                mediaController = ctrl
                ctrl.addListener(object : Player.Listener {
                    override fun onPlaybackStateChanged(state: Int) {
                        audioEof = (state == Player.STATE_ENDED)
                        snapshotAudio(ctrl)
                    }
                    override fun onIsPlayingChanged(isPlaying: Boolean) {
                        snapshotAudio(ctrl)
                    }
                })
                pendingAudioItem?.let { item ->
                    pendingAudioItem = null
                    audioEof = false
                    ctrl.setMediaItem(item)
                    ctrl.playWhenReady = true
                    ctrl.prepare()
                    snapshotAudio(ctrl)
                }
            } catch (_: Throwable) {}
        }, ContextCompat.getMainExecutor(this))
    }

    private fun snapshotAudio(p: Player) {
        audioIsPlaying = p.isPlaying
        audioPosSecs = p.currentPosition / 1000.0
        val d = p.duration
        audioDurSecs = if (d != C.TIME_UNSET && d > 0) d / 1000.0 else 0.0
    }

    fun getSafeAreaInsets(): String {
        val density = resources.displayMetrics.density.coerceAtLeast(1f)
        val statusRes = resources.getIdentifier("status_bar_height", "dimen", "android")
        val navRes = resources.getIdentifier("navigation_bar_height", "dimen", "android")
        val topPx = if (statusRes > 0) resources.getDimensionPixelSize(statusRes) else (28 * density).toInt()
        val botPx = if (navRes > 0) resources.getDimensionPixelSize(navRes) else (16 * density).toInt()
        val topDp = (topPx / density).coerceIn(24f, 64f)
        val botDp = (botPx / density).coerceIn(8f, 64f)
        return "$topDp|$botDp"
    }

    fun openUrl(url: String) {
        runOnUiThread {
            try {
                val intent = Intent(Intent.ACTION_VIEW, Uri.parse(url))
                intent.addFlags(Intent.FLAG_ACTIVITY_NEW_TASK)
                startActivity(intent)
            } catch (_: Throwable) {}
        }
    }

    fun copyToClipboard(text: String): Boolean {
        return try {
            val cm = getSystemService(Context.CLIPBOARD_SERVICE) as ClipboardManager
            cm.setPrimaryClip(ClipData.newPlainText("OmniMedia", text))
            true
        } catch (_: Throwable) {
            false
        }
    }

    fun openVideoPlayer(
        url: String,
        title: String,
        mediaKey: String,
        mediaType: String,
        epLabel: String,
        startSecs: Double,
        maxHeight: Int,
        headersJson: String,
        subsJson: String,
    ) {
        runOnUiThread {
            mediaController?.pause()
            val intent = Intent(this, PlayerActivity::class.java).apply {
                putExtra("url", url)
                putExtra("title", title)
                putExtra("media_key", mediaKey)
                putExtra("media_type", mediaType)
                putExtra("ep_label", epLabel)
                putExtra("start_secs", startSecs)
                putExtra("max_height", maxHeight)
                putExtra("headers_json", headersJson)
                putExtra("subs_json", subsJson)
            }
            startActivity(intent)
        }
    }

    fun pickLocalMediaFile(maxHeight: Int) {
        runOnUiThread {
            pendingMaxHeight = maxHeight
            try {
                val intent = Intent(Intent.ACTION_OPEN_DOCUMENT).apply {
                    addCategory(Intent.CATEGORY_OPENABLE)
                    type = "*/*"
                    putExtra(Intent.EXTRA_MIME_TYPES, arrayOf("video/*", "audio/*"))
                }
                @Suppress("DEPRECATION")
                startActivityForResult(intent, REQ_PICK_MEDIA)
            } catch (_: Throwable) {}
        }
    }

    /** Strictly audio-only picker (never shows videos!). If `forPlaylist` is non-empty, allows selecting multiple songs to add to that playlist. */
    fun pickLocalAudioOnly(forPlaylist: String) {
        runOnUiThread {
            pendingAudioPlaylist = forPlaylist
            try {
                val intent = Intent(Intent.ACTION_OPEN_DOCUMENT).apply {
                    addCategory(Intent.CATEGORY_OPENABLE)
                    type = "audio/*"
                    if (forPlaylist.isNotEmpty()) {
                        putExtra(Intent.EXTRA_ALLOW_MULTIPLE, true)
                    }
                    addFlags(
                        Intent.FLAG_GRANT_READ_URI_PERMISSION or
                            Intent.FLAG_GRANT_PERSISTABLE_URI_PERMISSION
                    )
                }
                @Suppress("DEPRECATION")
                startActivityForResult(intent, REQ_PICK_AUDIO)
            } catch (_: Throwable) {}
        }
    }

    private fun queryDisplayName(uri: Uri): String {
        try {
            contentResolver.query(uri, arrayOf(OpenableColumns.DISPLAY_NAME), null, null, null)?.use { c ->
                if (c.moveToFirst()) {
                    val idx = c.getColumnIndex(OpenableColumns.DISPLAY_NAME)
                    if (idx >= 0) {
                        val n = c.getString(idx)
                        if (!n.isNullOrBlank()) return n
                    }
                }
            }
        } catch (_: Throwable) {}
        return uri.lastPathSegment?.substringAfterLast('/')?.substringAfterLast(':') ?: "Local Audio"
    }

    private fun cleanAudioTitle(rawName: String): String {
        val dot = rawName.lastIndexOf('.')
        return if (dot > 0) rawName.substring(0, dot) else rawName
    }

    fun listAudioFilesInTree(treeUriStr: String): String {
        val arr = JSONArray()
        try {
            val root = DocumentFile.fromTreeUri(this, Uri.parse(treeUriStr)) ?: return "[]"
            val audioExts = setOf("mp3", "flac", "wav", "m4a", "aac", "ogg", "opus", "webm", "alac", "aiff", "aif", "wv")

            fun walk(dir: DocumentFile, folderName: String, depth: Int) {
                if (depth > 3 || arr.length() >= 1000) return
                for (f in dir.listFiles()) {
                    if (f.isDirectory) {
                        walk(f, f.name ?: folderName, depth + 1)
                    } else if (f.isFile) {
                        val name = f.name ?: continue
                        val ext = name.substringAfterLast('.', "").lowercase()
                        val mime = f.type ?: ""
                        if (ext !in audioExts && !mime.startsWith("audio/")) continue
                        val titleClean = cleanAudioTitle(name)
                        val (artist, title) = if (titleClean.contains(" - ")) {
                            val parts = titleClean.split(" - ", limit = 2)
                            Pair(parts[0].trim(), parts[1].trim())
                        } else {
                            Pair(folderName, titleClean)
                        }
                        val badge = if (ext.isNotEmpty()) ext.uppercase() else "AUDIO"
                        arr.put(
                            JSONObject().apply {
                                put("uri", f.uri.toString())
                                put("title", title)
                                put("artist", artist)
                                put("album", folderName)
                                put("badge", badge)
                            }
                        )
                    }
                }
            }
            walk(root, root.name ?: "Music Folder", 0)
        } catch (_: Throwable) {}
        return arr.toString()
    }

    fun pickExportFile(kind: String, stagedPath: String, suggestedName: String) {
        runOnUiThread {
            pendingExportKind = kind
            pendingExportStagedPath = stagedPath
            try {
                val intent = Intent(Intent.ACTION_CREATE_DOCUMENT).apply {
                    addCategory(Intent.CATEGORY_OPENABLE)
                    type = "application/octet-stream"
                    putExtra(Intent.EXTRA_TITLE, suggestedName)
                }
                @Suppress("DEPRECATION")
                startActivityForResult(intent, REQ_EXPORT_FILE)
            } catch (t: Throwable) {
                nativeOnSafEvent("export", kind, "", t.message ?: "Picker failed", false)
            }
        }
    }

    fun pickImportFile(kind: String) {
        runOnUiThread {
            pendingImportKind = kind
            try {
                val intent = Intent(Intent.ACTION_OPEN_DOCUMENT).apply {
                    addCategory(Intent.CATEGORY_OPENABLE)
                    type = "*/*"
                }
                @Suppress("DEPRECATION")
                startActivityForResult(intent, REQ_IMPORT_FILE)
            } catch (_: Throwable) {}
        }
    }

    fun pickFolderTree(kind: String) {
        runOnUiThread {
            pendingFolderKind = kind
            try {
                val intent = Intent(Intent.ACTION_OPEN_DOCUMENT_TREE).apply {
                    addFlags(
                        Intent.FLAG_GRANT_READ_URI_PERMISSION or
                            Intent.FLAG_GRANT_WRITE_URI_PERMISSION or
                            Intent.FLAG_GRANT_PERSISTABLE_URI_PERMISSION
                    )
                }
                @Suppress("DEPRECATION")
                startActivityForResult(intent, REQ_PICK_FOLDER)
            } catch (_: Throwable) {}
        }
    }

    fun copyFileToFolderTree(treeUriStr: String, srcPath: String, destFilename: String, mime: String): Boolean {
        return try {
            val treeUri = Uri.parse(treeUriStr)
            val dir = DocumentFile.fromTreeUri(this, treeUri) ?: return false
            dir.findFile(destFilename)?.delete()
            val target = dir.createFile(mime, destFilename) ?: return false
            contentResolver.openOutputStream(target.uri)?.use { out ->
                FileInputStream(File(srcPath)).use { inp -> inp.copyTo(out) }
            } ?: return false
            true
        } catch (_: Throwable) {
            false
        }
    }

    @Deprecated("Handled for NativeActivity compatibility")
    override fun onActivityResult(requestCode: Int, resultCode: Int, data: Intent?) {
        super.onActivityResult(requestCode, resultCode, data)
        if (resultCode != Activity.RESULT_OK || data == null) return

        if (requestCode == REQ_PICK_AUDIO) {
            val uris = mutableListOf<Uri>()
            val clip = data.clipData
            if (clip != null) {
                for (i in 0 until clip.itemCount) {
                    clip.getItemAt(i)?.uri?.let { uris.add(it) }
                }
            } else {
                data.data?.let { uris.add(it) }
            }
            if (uris.isEmpty()) return

            if (pendingAudioPlaylist.isNotEmpty()) {
                val arr = JSONArray()
                for (u in uris) {
                    try { contentResolver.takePersistableUriPermission(u, Intent.FLAG_GRANT_READ_URI_PERMISSION) } catch (_: Throwable) {}
                    val clean = cleanAudioTitle(queryDisplayName(u))
                    arr.put(JSONObject().apply {
                        put("uri", u.toString())
                        put("title", clean)
                    })
                }
                nativeOnSafEvent("audio_added", pendingAudioPlaylist, arr.toString(), "", true)
            } else {
                val u = uris.first()
                try { contentResolver.takePersistableUriPermission(u, Intent.FLAG_GRANT_READ_URI_PERMISSION) } catch (_: Throwable) {}
                val clean = cleanAudioTitle(queryDisplayName(u))
                audioPlay(u.toString(), clean)
                nativeOnSafEvent("audio_started", u.toString(), clean, "", true)
            }
            return
        }

        val uri = data.data ?: return

        when (requestCode) {
            REQ_PICK_MEDIA -> {
                try { contentResolver.takePersistableUriPermission(uri, Intent.FLAG_GRANT_READ_URI_PERMISSION) } catch (_: Throwable) {}
                val mime = contentResolver.getType(uri) ?: "video/*"
                val rawName = queryDisplayName(uri)
                val cleanName = cleanAudioTitle(rawName)
                if (mime.startsWith("audio/")) {
                    audioPlay(uri.toString(), cleanName)
                    nativeOnSafEvent("audio_started", uri.toString(), cleanName, "", true)
                } else {
                    openVideoPlayer(uri.toString(), cleanName, "", "local", "Local Video", 0.0, pendingMaxHeight, "{}", "[]")
                }
            }
            REQ_EXPORT_FILE -> {
                try {
                    val src = File(pendingExportStagedPath)
                    contentResolver.openOutputStream(uri)?.use { out ->
                        FileInputStream(src).use { inp -> inp.copyTo(out) }
                    }
                    nativeOnSafEvent("export", pendingExportKind, uri.lastPathSegment ?: "Saved", "Exported successfully", true)
                } catch (t: Throwable) {
                    nativeOnSafEvent("export", pendingExportKind, "", t.message ?: "Write failed", false)
                }
            }
            REQ_IMPORT_FILE -> {
                try {
                    val tmp = File(cacheDir, "saf_import_${System.currentTimeMillis()}.bin")
                    contentResolver.openInputStream(uri)?.use { inp ->
                        FileOutputStream(tmp).use { out -> inp.copyTo(out) }
                    }
                    nativeOnSafEvent("import", pendingImportKind, tmp.absolutePath, uri.lastPathSegment ?: "", true)
                } catch (_: Throwable) {}
            }
            REQ_PICK_FOLDER -> {
                try {
                    val takeFlags = Intent.FLAG_GRANT_READ_URI_PERMISSION or Intent.FLAG_GRANT_WRITE_URI_PERMISSION
                    contentResolver.takePersistableUriPermission(uri, takeFlags)
                } catch (_: Throwable) {}
                val label = DocumentFile.fromTreeUri(this, uri)?.name ?: (uri.lastPathSegment ?: "Selected Folder")
                nativeOnSafEvent("folder", pendingFolderKind, uri.toString(), label, true)
            }
        }
    }

    // === Fast On-Device Web Audio Streaming + Save ===
    fun resolveWebAudioUrl(artist: String, title: String, quality: String): String {
        return WebAudioExtractor.resolveStreamUrl(artist, title, quality)
    }

    fun resolveAndCacheWebAudio(artist: String, title: String, quality: String, cacheDir: String, stem: String): String {
        return WebAudioExtractor.resolveAndCache(artist, title, quality, cacheDir, stem)
    }

    // === Embedded Media3 Audio Controls (Backed by MusicPlaybackService -> Spotify-style Dropdown Bar!) ===
    override fun dispatchKeyEvent(event: KeyEvent): Boolean {
        val code = event.keyCode
        if (event.action == KeyEvent.ACTION_UP &&
            (code == KeyEvent.KEYCODE_ENTER || code == KeyEvent.KEYCODE_NUMPAD_ENTER)
        ) {
            try {
                val imm = getSystemService(Context.INPUT_METHOD_SERVICE) as? InputMethodManager
                val tok = window?.decorView?.windowToken
                if (tok != null) imm?.hideSoftInputFromWindow(tok, 0)
            } catch (_: Throwable) {}
            try {
                nativeOnSafEvent("ime_submit", "", "", "", true)
            } catch (_: Throwable) {}
        }
        return super.dispatchKeyEvent(event)
    }

    fun hideSoftKeyboard() {
        runOnUiThread {
            try {
                val imm = getSystemService(Context.INPUT_METHOD_SERVICE) as? InputMethodManager
                val tok = window?.decorView?.windowToken
                if (tok != null) imm?.hideSoftInputFromWindow(tok, 0)
            } catch (_: Throwable) {}
        }
    }

    fun audioPlay(urlOrPath: String, title: String) {
        audioPlayMetaFull(urlOrPath, title, "OmniMedia", "", "")
    }

    fun audioPlayMeta(urlOrPath: String, title: String, artist: String, artworkUrl: String) {
        audioPlayMetaFull(urlOrPath, title, artist, "", artworkUrl)
    }

    fun audioPlayMetaFull(
        urlOrPath: String,
        title: String,
        artist: String,
        album: String,
        artworkUrl: String,
    ) {
        val uri = if (urlOrPath.startsWith("http") || urlOrPath.startsWith("content://") || urlOrPath.startsWith("file://")) {
            Uri.parse(urlOrPath)
        } else {
            Uri.fromFile(File(urlOrPath))
        }
        val cleanTitle = title.ifEmpty { "OmniMedia Audio" }
        val cleanArtist = artist.ifEmpty { "OmniMedia" }
        val cleanAlbum = album.trim()
        val metaBuilder = MediaMetadata.Builder()
            .setTitle(cleanTitle)
            .setDisplayTitle(cleanTitle)
            .setArtist(cleanArtist)
            .setSubtitle(if (cleanAlbum.isNotEmpty()) "$cleanArtist • $cleanAlbum" else cleanArtist)
        if (cleanAlbum.isNotEmpty()) {
            metaBuilder.setAlbumTitle(cleanAlbum)
        }
        if (artworkUrl.startsWith("http")) {
            metaBuilder.setArtworkUri(Uri.parse(artworkUrl))
        } else if (urlOrPath.startsWith("content://") || urlOrPath.startsWith("file://") || File(urlOrPath).isFile) {
            metaBuilder.setArtworkUri(uri)
        }
        val item = MediaItem.Builder()
            .setUri(uri)
            .setMediaMetadata(metaBuilder.build())
            .build()

        runOnUiThread {
            ensureMediaController()
            val ctrl = mediaController
            if (ctrl != null) {
                audioEof = false
                ctrl.setMediaItem(item)
                ctrl.playWhenReady = true
                ctrl.prepare()
                snapshotAudio(ctrl)
            } else {
                pendingAudioItem = item
            }
        }
    }

    fun audioTogglePause() {
        runOnUiThread {
            ensureMediaController()
            val ctrl = mediaController ?: return@runOnUiThread
            if (ctrl.isPlaying) ctrl.pause() else ctrl.play()
            snapshotAudio(ctrl)
        }
    }

    fun audioSeek(secs: Double) {
        runOnUiThread {
            val ctrl = mediaController ?: return@runOnUiThread
            ctrl.seekTo((secs.coerceAtLeast(0.0) * 1000.0).toLong())
            snapshotAudio(ctrl)
        }
    }

    fun audioPollState(): String {
        runOnUiThread { mediaController?.let { snapshotAudio(it) } }
        val p = if (audioIsPlaying) "1" else "0"
        val e = if (audioEof) "1" else "0"
        return "$p|$audioPosSecs|$audioDurSecs|$e"
    }

    // === Native On-Device Mihon / Tachiyomi APK Extension Runtime ===
    fun listInstalledMangaExtensions(): String {
        MihonRuntime.initInjekt(application)
        return MihonRuntime.scanAndLoadExtensions(this)
    }

    fun listLoadedMangaSources(): String {
        return MihonRuntime.listLoadedSourcesJson()
    }

    fun mihonSearchManga(sourceKey: String, query: String, page: Int): String {
        return MihonRuntime.searchMangaJson(sourceKey, query, page)
    }

    fun mihonFetchChapters(sourceKey: String, mangaUrl: String, mangaTitle: String): String {
        return MihonRuntime.fetchChaptersJson(sourceKey, mangaUrl, mangaTitle)
    }

    fun mihonFetchPageImage(sourceKey: String, index: Int, pageUrl: String, imageUrl: String): ByteArray? {
        return MihonRuntime.fetchPageImageBytes(sourceKey, index, pageUrl, imageUrl)
    }

    fun mihonFetchCoverImage(sourceKey: String, coverUrl: String): ByteArray? {
        return MihonRuntime.fetchCoverImageBytes(sourceKey, coverUrl)
    }

    fun mihonFetchPages(sourceKey: String, chapterUrl: String): String {
        return MihonRuntime.fetchPagesJson(sourceKey, chapterUrl)
    }

    fun installApkFile(filePath: String) {
        runOnUiThread {
            try {
                val file = File(filePath)
                val uri = FileProvider.getUriForFile(this, "${packageName}.fileprovider", file)
                val intent = Intent(Intent.ACTION_VIEW).apply {
                    setDataAndType(uri, "application/vnd.android.package-archive")
                    addFlags(Intent.FLAG_GRANT_READ_URI_PERMISSION or Intent.FLAG_ACTIVITY_NEW_TASK)
                }
                startActivity(intent)
            } catch (_: Throwable) {}
        }
    }

    fun uninstallPackage(pkgName: String) {
        runOnUiThread {
            try {
                val intent = Intent(Intent.ACTION_DELETE, Uri.parse("package:$pkgName"))
                intent.addFlags(Intent.FLAG_ACTIVITY_NEW_TASK)
                startActivity(intent)
            } catch (_: Throwable) {}
        }
    }

    override fun onDestroy() {
        controllerFuture?.let { MediaController.releaseFuture(it) }
        controllerFuture = null
        mediaController = null
        super.onDestroy()
    }
}
