package com.omnimedia.app

import android.app.PendingIntent
import android.content.Intent
import androidx.annotation.OptIn
import androidx.media3.common.AudioAttributes
import androidx.media3.common.C
import androidx.media3.common.ForwardingPlayer
import androidx.media3.common.Player
import androidx.media3.common.util.UnstableApi
import androidx.media3.datasource.DefaultDataSource
import androidx.media3.datasource.okhttp.OkHttpDataSource
import androidx.media3.exoplayer.DefaultLoadControl
import androidx.media3.exoplayer.DefaultRenderersFactory
import androidx.media3.exoplayer.ExoPlayer
import androidx.media3.exoplayer.source.DefaultMediaSourceFactory
import androidx.media3.session.MediaSession
import androidx.media3.session.MediaSessionService

/**
 * Official Media3 MediaSessionService for OmniMedia:
 *  - Displays the native Spotify-style media control bar in Android's dropdown notification shade & lockscreen
 *    (Album Cover Art, Track Title, Artist, Seekbar, Prev, Play/Pause, Next)
 *  - Keeps music playing seamlessly in the background when screen is off or switching apps
 *  - Routes Prev / Next notification & Bluetooth headset buttons directly back to Rust's playlist queue!
 */
@OptIn(UnstableApi::class)
class MusicPlaybackService : MediaSessionService() {

    private var player: ExoPlayer? = null
    private var mediaSession: MediaSession? = null

    override fun onCreate() {
        super.onCreate()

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
