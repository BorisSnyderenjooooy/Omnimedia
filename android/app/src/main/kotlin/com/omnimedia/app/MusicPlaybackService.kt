package com.omnimedia.app

import android.app.PendingIntent
import android.content.Context
import android.content.Intent
import android.graphics.Bitmap
import android.graphics.BitmapFactory
import android.media.MediaMetadataRetriever
import android.net.Uri
import android.util.LruCache
import androidx.annotation.OptIn
import androidx.media3.common.AudioAttributes
import androidx.media3.common.C
import androidx.media3.common.ForwardingPlayer
import androidx.media3.common.Player
import androidx.media3.common.util.BitmapLoader
import androidx.media3.common.util.UnstableApi
import androidx.media3.datasource.DefaultDataSource
import androidx.media3.datasource.okhttp.OkHttpDataSource
import androidx.media3.exoplayer.DefaultLoadControl
import androidx.media3.exoplayer.DefaultRenderersFactory
import androidx.media3.exoplayer.ExoPlayer
import androidx.media3.exoplayer.source.DefaultMediaSourceFactory
import androidx.media3.session.DefaultMediaNotificationProvider
import androidx.media3.session.MediaSession
import androidx.media3.session.MediaSessionService
import com.google.common.util.concurrent.ListenableFuture
import com.google.common.util.concurrent.SettableFuture
import java.io.File
import java.util.concurrent.Executors

/**
 * Lossless full-resolution ARGB_8888 BitmapLoader for Android's dropdown MediaStyle notification & lockscreen:
 *  - Never downscales 640x640 / 600x600 album art (inScaled = false, ARGB_8888)
 *  - Reuses WebAudioExtractor.streamClient warm HTTP pool + 16-entry RAM LRU cache for instant cover switching
 *  - Extracts embedded ID3/FLAC album art automatically for local audio files when available
 */
@OptIn(UnstableApi::class)
class HighResArtworkLoader(private val appContext: Context) : BitmapLoader {

    private val executor = Executors.newFixedThreadPool(2)
    private val cache = LruCache<String, Bitmap>(16)

    private fun decodeLossless(bytes: ByteArray): Bitmap? {
        val opts = BitmapFactory.Options().apply {
            inPreferredConfig = Bitmap.Config.ARGB_8888
            inScaled = false
        }
        return BitmapFactory.decodeByteArray(bytes, 0, bytes.size, opts)
    }

    override fun supportsMimeType(mimeType: String): Boolean {
        return mimeType.startsWith("image/", ignoreCase = true)
    }

    override fun decodeBitmap(data: ByteArray): ListenableFuture<Bitmap> {
        val future = SettableFuture.create<Bitmap>()
        executor.execute {
            try {
                val bmp = decodeLossless(data)
                if (bmp != null) {
                    future.set(bmp)
                } else {
                    future.setException(IllegalArgumentException("Could not decode artwork bytes"))
                }
            } catch (t: Throwable) {
                future.setException(t)
            }
        }
        return future
    }

    override fun loadBitmap(uri: Uri): ListenableFuture<Bitmap> {
        val key = uri.toString()
        cache.get(key)?.let { hit ->
            if (!hit.isRecycled) {
                return SettableFuture.create<Bitmap>().apply { set(hit) }
            }
        }

        val future = SettableFuture.create<Bitmap>()
        executor.execute {
            try {
                val bmp: Bitmap? = when {
                    key.startsWith("http://") || key.startsWith("https://") -> {
                        val req = okhttp3.Request.Builder()
                            .url(key)
                            .header("User-Agent", WebAudioExtractor.USER_AGENT)
                            .build()
                        WebAudioExtractor.streamClient.newCall(req).execute().use { resp ->
                            if (!resp.isSuccessful) null
                            else resp.body?.bytes()?.let { decodeLossless(it) }
                        }
                    }
                    key.startsWith("content://") -> {
                        var decoded: Bitmap? = null
                        try {
                            appContext.contentResolver.openInputStream(uri)?.use { ins ->
                                decoded = decodeLossless(ins.readBytes())
                            }
                        } catch (_: Throwable) {}
                        if (decoded == null) {
                            val mmr = MediaMetadataRetriever()
                            try {
                                mmr.setDataSource(appContext, uri)
                                mmr.embeddedPicture?.let { decoded = decodeLossless(it) }
                            } catch (_: Throwable) {
                            } finally {
                                try { mmr.release() } catch (_: Throwable) {}
                            }
                        }
                        decoded
                    }
                    key.startsWith("file://") -> {
                        val f = File(uri.path ?: "")
                        if (f.isFile) {
                            val mmr = MediaMetadataRetriever()
                            try {
                                mmr.setDataSource(f.absolutePath)
                                mmr.embeddedPicture?.let { decodeLossless(it) }
                            } catch (_: Throwable) {
                                null
                            } finally {
                                try { mmr.release() } catch (_: Throwable) {}
                            }
                        } else null
                    }
                    else -> null
                }

                if (bmp != null) {
                    cache.put(key, bmp)
                    future.set(bmp)
                } else {
                    future.setException(IllegalStateException("Unable to load artwork from $key"))
                }
            } catch (t: Throwable) {
                future.setException(t)
            }
        }
        return future
    }
}

/**
 * Official Media3 MediaSessionService for OmniMedia:
 *  - High-resolution Spotify-style media control bar in Android's dropdown notification shade & lockscreen
 *    (Full-Res ARGB_8888 Album Art, OmniMedia Icon, Track Title, Artist, Album, Seekbar, Prev, Play/Pause, Next)
 *  - Keeps music playing seamlessly in the background when screen is off or switching apps
 *  - Routes Prev / Next notification & Bluetooth headset buttons directly back to Rust's playlist queue
 */
@OptIn(UnstableApi::class)
class MusicPlaybackService : MediaSessionService() {

    private var player: ExoPlayer? = null
    private var mediaSession: MediaSession? = null

    override fun onCreate() {
        super.onCreate()

        // Use OmniMedia's crisp app icon in the notification shade & status bar!
        val notifProvider = DefaultMediaNotificationProvider.Builder(this).build().apply {
            setSmallIcon(R.drawable.ic_launcher)
        }
        setMediaNotificationProvider(notifProvider)

        val renderers = DefaultRenderersFactory(this)
            .setExtensionRendererMode(DefaultRenderersFactory.EXTENSION_RENDERER_MODE_ON)
            .setEnableDecoderFallback(true)

        // `streamClient` automatically injects the exact matching client User-Agent per resolved URL!
        val okFactory = OkHttpDataSource.Factory(WebAudioExtractor.streamClient)
        val dsFactory = DefaultDataSource.Factory(this, okFactory)

        val loadControl = DefaultLoadControl.Builder()
            .setBufferDurationsMs(3_000, 35_000, 150, 400)
            .build()

        val audioAttrs = AudioAttributes.Builder()
            .setUsage(C.USAGE_MEDIA)
            .setContentType(C.AUDIO_CONTENT_TYPE_MUSIC)
            .build()

        val exo = ExoPlayer.Builder(this, renderers)
            .setLoadControl(loadControl)
            .setAudioAttributes(audioAttrs, true)
            .setHandleAudioBecomingNoisy(true)
            .setMediaSourceFactory(DefaultMediaSourceFactory(dsFactory))
            .build()

        // ForwardingPlayer advertises Prev/Next commands so Android's dropdown bar ALWAYS shows Prev & Next!
        val forwardingPlayer = object : ForwardingPlayer(exo) {
            override fun getAvailableCommands(): Player.Commands {
                return super.getAvailableCommands().buildUpon()
                    .add(Player.COMMAND_SEEK_TO_NEXT)
                    .add(Player.COMMAND_SEEK_TO_NEXT_MEDIA_ITEM)
                    .add(Player.COMMAND_SEEK_TO_PREVIOUS)
                    .add(Player.COMMAND_SEEK_TO_PREVIOUS_MEDIA_ITEM)
                    .build()
            }

            override fun isCommandAvailable(command: Int): Boolean {
                return when (command) {
                    Player.COMMAND_SEEK_TO_NEXT,
                    Player.COMMAND_SEEK_TO_NEXT_MEDIA_ITEM,
                    Player.COMMAND_SEEK_TO_PREVIOUS,
                    Player.COMMAND_SEEK_TO_PREVIOUS_MEDIA_ITEM -> true
                    else -> super.isCommandAvailable(command)
                }
            }

            override fun hasNextMediaItem(): Boolean = true
            override fun hasPreviousMediaItem(): Boolean = true

            override fun seekToNext() {
                try { OmniMediaActivity.nativeOnSafEvent("media_cmd", "next", "", "", true) } catch (_: Throwable) {}
            }

            override fun seekToNextMediaItem() {
                try { OmniMediaActivity.nativeOnSafEvent("media_cmd", "next", "", "", true) } catch (_: Throwable) {}
            }

            override fun seekToPrevious() {
                try { OmniMediaActivity.nativeOnSafEvent("media_cmd", "prev", "", "", true) } catch (_: Throwable) {}
            }

            override fun seekToPreviousMediaItem() {
                try { OmniMediaActivity.nativeOnSafEvent("media_cmd", "prev", "", "", true) } catch (_: Throwable) {}
            }
        }

        val launchIntent = Intent(this, OmniMediaActivity::class.java).apply {
            flags = Intent.FLAG_ACTIVITY_SINGLE_TOP or Intent.FLAG_ACTIVITY_CLEAR_TOP
        }
        val sessionActivityPendingIntent = PendingIntent.getActivity(
            this,
            0,
            launchIntent,
            PendingIntent.FLAG_IMMUTABLE or PendingIntent.FLAG_UPDATE_CURRENT,
        )

        player = exo
        mediaSession = MediaSession.Builder(this, forwardingPlayer)
            .setBitmapLoader(HighResArtworkLoader(applicationContext))
            .setSessionActivity(sessionActivityPendingIntent)
            .build()
    }

    override fun onGetSession(controllerInfo: MediaSession.ControllerInfo): MediaSession? {
        return mediaSession
    }

    override fun onTaskRemoved(rootIntent: Intent?) {
        val p = player
        if (p == null || !p.playWhenReady || p.mediaItemCount == 0) {
            stopSelf()
        }
    }

    override fun onDestroy() {
        mediaSession?.run {
            release()
            mediaSession = null
        }
        player?.release()
        player = null
        super.onDestroy()
    }
}
