package com.omnimedia.app

import android.app.AlertDialog
import android.content.Intent
import android.graphics.Color
import android.net.Uri
import android.os.Build
import android.os.Bundle
import android.os.Handler
import android.os.Looper
import android.view.Gravity
import android.view.View
import android.view.WindowManager
import android.widget.Button
import android.widget.FrameLayout
import android.widget.LinearLayout
import android.widget.SeekBar
import android.widget.TextView
import androidx.appcompat.app.AppCompatActivity
import androidx.core.view.WindowCompat
import androidx.core.view.WindowInsetsCompat
import androidx.core.view.WindowInsetsControllerCompat
import org.json.JSONArray
import org.json.JSONObject
import org.videolan.libvlc.LibVLC
import org.videolan.libvlc.Media
import org.videolan.libvlc.MediaPlayer
import org.videolan.libvlc.interfaces.IMedia
import org.videolan.libvlc.util.VLCVideoLayout

class PlayerActivity : AppCompatActivity() {

    companion object {
        init {
            try { System.loadLibrary("omnimedia") } catch (_: Throwable) {}
        }

        @JvmStatic
        external fun nativeSaveVideoProgress(
            mediaKey: String,
            mediaType: String,
            title: String,
            epLabel: String,
            url: String,
            posSecs: Double,
            durSecs: Double,
        )
    }

    private data class SubTrack(val label: String, val lang: String, val url: String)

    private var libVlc: LibVLC? = null
    private var mediaPlayer: MediaPlayer? = null
    private lateinit var videoLayout: VLCVideoLayout
    private lateinit var hudOverlay: FrameLayout
    private lateinit var statusBanner: TextView
    private lateinit var errorBox: LinearLayout
    private lateinit var errorText: TextView
    private lateinit var playPauseBtn: Button
    private lateinit var decBtn: Button
    private lateinit var timeTxt: TextView
    private lateinit var seekBar: SeekBar

    private var mediaKey = ""
    private var mediaType = "movie"
    private var mediaTitle = ""
    private var epLabel = ""
    private var streamUrl = ""
    private var startSecs = 0.0
    private var maxHeight = 0
    private var headersJson = "{}"
    private val availableSubs = mutableListOf<SubTrack>()

    private var forceSoftware = false
    private var hudVisible = true
    private var isUserSeeking = false
    private var seekApplied = false
    private var lastReportMs = 0L
    private var scaleIdx = 0
    private val speeds = floatArrayOf(1.0f, 1.25f, 1.5f, 2.0f, 0.75f)
    private var speedIdx = 0

    private val handler = Handler(Looper.getMainLooper())
    private val hideHudRunnable = Runnable { setHudVisible(false) }

    override fun onCreate(savedInstanceState: Bundle?) {
        super.onCreate(savedInstanceState)
        window.addFlags(WindowManager.LayoutParams.FLAG_KEEP_SCREEN_ON)
        if (Build.VERSION.SDK_INT >= Build.VERSION_CODES.P) {
            window.attributes = window.attributes.apply {
                layoutInDisplayCutoutMode = WindowManager.LayoutParams.LAYOUT_IN_DISPLAY_CUTOUT_MODE_SHORT_EDGES
            }
        }
        hideSystemBars()

        streamUrl = intent.getStringExtra("url") ?: ""
        mediaTitle = intent.getStringExtra("title") ?: "OmniMedia Player"
        mediaKey = intent.getStringExtra("media_key") ?: ""
        mediaType = intent.getStringExtra("media_type") ?: "movie"
        epLabel = intent.getStringExtra("ep_label") ?: ""
        startSecs = intent.getDoubleExtra("start_secs", 0.0)
        maxHeight = intent.getIntExtra("max_height", 0)
        headersJson = intent.getStringExtra("headers_json") ?: "{}"
        parseSubtitles(intent.getStringExtra("subs_json") ?: "[]")

        val root = FrameLayout(this).apply { setBackgroundColor(Color.BLACK) }

        videoLayout = VLCVideoLayout(this).apply {
            layoutParams = FrameLayout.LayoutParams(
                FrameLayout.LayoutParams.MATCH_PARENT,
                FrameLayout.LayoutParams.MATCH_PARENT,
            )
            setOnClickListener { setHudVisible(!hudVisible) }
        }
        root.addView(videoLayout)

        statusBanner = TextView(this).apply {
            text = "Connecting (LibVLC FFmpeg)..."
            setTextColor(Color.WHITE)
            textSize = 13f
            setBackgroundColor(Color.argb(180, 13, 16, 23))
            setPadding(24, 10, 24, 10)
            layoutParams = FrameLayout.LayoutParams(
                FrameLayout.LayoutParams.WRAP_CONTENT,
                FrameLayout.LayoutParams.WRAP_CONTENT,
                Gravity.CENTER,
            )
        }
        root.addView(statusBanner)

        errorBox = LinearLayout(this).apply {
            orientation = LinearLayout.VERTICAL
            gravity = Gravity.CENTER
            visibility = View.GONE
            setBackgroundColor(Color.argb(230, 18, 22, 32))
            setPadding(32, 24, 32, 24)
            layoutParams = FrameLayout.LayoutParams(
                FrameLayout.LayoutParams.WRAP_CONTENT,
                FrameLayout.LayoutParams.WRAP_CONTENT,
                Gravity.CENTER,
            )
        }
        errorText = TextView(this).apply {
            setTextColor(Color.parseColor("#f87171"))
            textSize = 13f
            gravity = Gravity.CENTER
            setPadding(0, 0, 0, 14)
        }
        val errBtns = LinearLayout(this).apply {
            orientation = LinearLayout.HORIZONTAL
            gravity = Gravity.CENTER
        }
        val swBtn = Button(this).apply {
            text = "Force SW"
            setTextColor(Color.WHITE)
            setBackgroundColor(Color.parseColor("#059669"))
            setOnClickListener {
                forceSoftware = true
                decBtn.text = "SW"
                initAndPlay()
            }
        }
        val retryBtn = Button(this).apply {
            text = "Retry"
            setTextColor(Color.WHITE)
            setBackgroundColor(Color.parseColor("#2563eb"))
            setOnClickListener { initAndPlay() }
        }
        val extBtn = Button(this).apply {
            text = "External"
            setTextColor(Color.WHITE)
            setBackgroundColor(Color.parseColor("#334155"))
            setOnClickListener { openExternalPlayer() }
        }
        errBtns.addView(swBtn)
        errBtns.addView(retryBtn)
        errBtns.addView(extBtn)
        errorBox.addView(errorText)
        errorBox.addView(errBtns)
        root.addView(errorBox)

        hudOverlay = FrameLayout(this).apply {
            layoutParams = FrameLayout.LayoutParams(
                FrameLayout.LayoutParams.MATCH_PARENT,
                FrameLayout.LayoutParams.MATCH_PARENT,
            )
        }

        val topBar = LinearLayout(this).apply {
            orientation = LinearLayout.HORIZONTAL
            gravity = Gravity.CENTER_VERTICAL
            setBackgroundColor(Color.argb(190, 10, 12, 18))
            setPadding(12, 10, 12, 10)
            layoutParams = FrameLayout.LayoutParams(
                FrameLayout.LayoutParams.MATCH_PARENT,
                FrameLayout.LayoutParams.WRAP_CONTENT,
                Gravity.TOP,
            )
        }

        fun makeBtn(label: String, onClick: Button.() -> Unit): Button = Button(this).apply {
            text = label
            textSize = 11f
            setTextColor(Color.WHITE)
            setBackgroundColor(Color.argb(190, 36, 44, 64))
            minWidth = 0
            minimumWidth = 0
            setPadding(16, 6, 16, 6)
            setOnClickListener {
                scheduleHudAutoHide()
                onClick(this)
            }
        }

        val backBtn = makeBtn("Back") { finish() }
        val titleTxt = TextView(this).apply {
            text = if (epLabel.isNotEmpty() && epLabel != "Local Video") "$mediaTitle  •  $epLabel" else mediaTitle
            setTextColor(Color.WHITE)
            textSize = 13f
            maxLines = 1
            setPadding(12, 0, 12, 0)
            layoutParams = LinearLayout.LayoutParams(0, LinearLayout.LayoutParams.WRAP_CONTENT, 1f)
        }
        decBtn = makeBtn("Auto") {
            val curMs = mediaPlayer?.getTime() ?: 0L
            if (curMs > 1000L) startSecs = curMs / 1000.0
            forceSoftware = !forceSoftware
            text = if (forceSoftware) "SW" else "Auto"
            initAndPlay()
        }
        val audioBtn = makeBtn("Audio") { showAudioTrackPicker() }
        val subsBtn = makeBtn("Subs") { showSubtitlePicker() }
        val fitBtn = makeBtn("Fit") {
            scaleIdx = (scaleIdx + 1) % 3
            val st = when (scaleIdx) {
                1 -> MediaPlayer.ScaleType.SURFACE_FILL
                2 -> MediaPlayer.ScaleType.SURFACE_16_9
                else -> MediaPlayer.ScaleType.SURFACE_BEST_FIT
            }
            mediaPlayer?.setAspectRatio(null)
            mediaPlayer?.setScale(0f)
            mediaPlayer?.setVideoScale(st)
            text = when (scaleIdx) {
                1 -> "Crop"
                2 -> "16:9"
                else -> "Fit"
            }
        }
        val speedBtn = makeBtn("1.0x") {
            speedIdx = (speedIdx + 1) % speeds.size
            val spd = speeds[speedIdx]
            mediaPlayer?.setRate(spd)
            text = "${spd}x"
        }

        topBar.addView(backBtn)
        topBar.addView(titleTxt)
        topBar.addView(decBtn)
        topBar.addView(audioBtn)
        topBar.addView(subsBtn)
        topBar.addView(fitBtn)
        topBar.addView(speedBtn)
        hudOverlay.addView(topBar)

        val bottomBar = LinearLayout(this).apply {
            orientation = LinearLayout.VERTICAL
            setBackgroundColor(Color.argb(190, 10, 12, 18))
            setPadding(16, 10, 16, 14)
            layoutParams = FrameLayout.LayoutParams(
                FrameLayout.LayoutParams.MATCH_PARENT,
                FrameLayout.LayoutParams.WRAP_CONTENT,
                Gravity.BOTTOM,
            )
        }

        val seekRow = LinearLayout(this).apply {
            orientation = LinearLayout.HORIZONTAL
            gravity = Gravity.CENTER_VERTICAL
        }
        timeTxt = TextView(this).apply {
            text = "00:00 / 00:00"
            setTextColor(Color.WHITE)
            textSize = 12f
            setPadding(0, 0, 14, 0)
        }
        seekBar = SeekBar(this).apply {
            max = 1000
            layoutParams = LinearLayout.LayoutParams(0, LinearLayout.LayoutParams.WRAP_CONTENT, 1f)
            setOnSeekBarChangeListener(object : SeekBar.OnSeekBarChangeListener {
                override fun onProgressChanged(sb: SeekBar?, progress: Int, fromUser: Boolean) {
                    if (fromUser) {
                        val dur = mediaPlayer?.getLength() ?: 0L
                        if (dur > 0) {
                            val targetMs = (dur * progress) / 1000L
                            timeTxt.text = "${fmtMs(targetMs)} / ${fmtMs(dur)}"
                        }
                    }
                }
                override fun onStartTrackingTouch(sb: SeekBar?) {
                    isUserSeeking = true
                    handler.removeCallbacks(hideHudRunnable)
                }
                override fun onStopTrackingTouch(sb: SeekBar?) {
                    isUserSeeking = false
                    val dur = mediaPlayer?.getLength() ?: 0L
                    if (dur > 0 && sb != null) {
                        mediaPlayer?.setTime((dur * sb.progress) / 1000L)
                    }
                    scheduleHudAutoHide()
                }
            })
        }
        seekRow.addView(timeTxt)
        seekRow.addView(seekBar)

        val btnRow = LinearLayout(this).apply {
            orientation = LinearLayout.HORIZONTAL
            gravity = Gravity.CENTER
            setPadding(0, 8, 0, 0)
        }
        val rewBtn = makeBtn("-10s") {
            val mp = mediaPlayer ?: return@makeBtn
            mp.setTime((mp.getTime() - 10_000L).coerceAtLeast(0L))
        }
        playPauseBtn = makeBtn("Pause") {
            val mp = mediaPlayer ?: return@makeBtn
            if (mp.isPlaying()) {
                mp.pause()
                text = "Play"
                reportProgress()
            } else {
                mp.play()
                text = "Pause"
            }
        }
        val fwdBtn = makeBtn("+10s") {
            val mp = mediaPlayer ?: return@makeBtn
            val dur = mp.getLength()
            val next = mp.getTime() + 10_000L
            mp.setTime(if (dur > 0) next.coerceAtMost(dur - 1000L) else next)
        }
        val extHudBtn = makeBtn("External") { openExternalPlayer() }

        btnRow.addView(rewBtn)
        btnRow.addView(playPauseBtn)
        btnRow.addView(fwdBtn)
        btnRow.addView(extHudBtn)

        bottomBar.addView(seekRow)
        bottomBar.addView(btnRow)
        hudOverlay.addView(bottomBar)
        root.addView(hudOverlay)

        setContentView(root)
        scheduleHudAutoHide()
        initAndPlay()
    }

    private fun parseSubtitles(subsJson: String) {
        availableSubs.clear()
        try {
            val arr = JSONArray(subsJson)
            for (i in 0 until arr.length()) {
                val s = arr.getJSONObject(i)
                val sUrl = s.optString("url", "")
                val sLang = s.optString("lang", "en")
                val sLabel = s.optString("label", sLang)
                if (sUrl.startsWith("http")) {
                    availableSubs.add(SubTrack(sLabel, sLang, sUrl))
                }
            }
        } catch (_: Throwable) {}
    }

    private fun setHudVisible(vis: Boolean) {
        hudVisible = vis
        hudOverlay.visibility = if (vis) View.VISIBLE else View.GONE
        if (vis) scheduleHudAutoHide() else handler.removeCallbacks(hideHudRunnable)
    }

    private fun scheduleHudAutoHide() {
        handler.removeCallbacks(hideHudRunnable)
        handler.postDelayed(hideHudRunnable, 4500L)
    }

    private fun showAudioTrackPicker() {
        val mp = mediaPlayer ?: return
        val tracks = mp.getAudioTracks() ?: emptyArray()
        if (tracks.isEmpty()) return
        val labels = tracks.map { it.name ?: "Track ${it.id}" }.toTypedArray()
        AlertDialog.Builder(this)
            .setTitle("Audio Track")
            .setItems(labels) { _, which ->
                mp.setAudioTrack(tracks[which].id)
            }
            .show()
    }

    private fun showSubtitlePicker() {
        val mp = mediaPlayer ?: return
        val embedded = mp.getSpuTracks() ?: emptyArray()
        val labels = mutableListOf<String>()
        val actions = mutableListOf<() -> Unit>()

        labels.add("Subtitles: Off")
        actions.add { mp.setSpuTrack(-1) }

        for (t in embedded) {
            if (t.id == -1) continue
            labels.add("[Embedded] ${t.name ?: "Sub ${t.id}"}")
            actions.add { mp.setSpuTrack(t.id) }
        }
        for (ext in availableSubs) {
            labels.add("[OpenSubtitles] ${ext.label}")
            actions.add {
                mp.addSlave(IMedia.Slave.Type.Subtitle, Uri.parse(ext.url), true)
            }
        }

        AlertDialog.Builder(this)
            .setTitle("Subtitles")
            .setItems(labels.toTypedArray()) { _, which ->
                actions.getOrNull(which)?.invoke()
            }
            .show()
    }

    private fun openExternalPlayer() {
        try {
            val intent = Intent(Intent.ACTION_VIEW).apply {
                setDataAndType(Uri.parse(streamUrl), "video/*")
                putExtra("title", mediaTitle)
                addFlags(Intent.FLAG_ACTIVITY_NEW_TASK)
            }
            startActivity(Intent.createChooser(intent, "Open in External Player"))
        } catch (_: Throwable) {}
    }

    private fun releaseVlc() {
        try {
            mediaPlayer?.stop()
            mediaPlayer?.detachViews()
            mediaPlayer?.release()
        } catch (_: Throwable) {}
        try {
            libVlc?.release()
        } catch (_: Throwable) {}
        mediaPlayer = null
        libVlc = null
    }

    private fun initAndPlay() {
        releaseVlc()
        seekApplied = false
        statusBanner.text = if (forceSoftware) "Opening stream (Software FFmpeg)..." else "Connecting (LibVLC FFmpeg)..."
        statusBanner.visibility = View.VISIBLE
        errorBox.visibility = View.GONE

        // Artifact-free 4K smooth streaming profile for low-end / 32-bit Android:
        //  - 32 MiB HTTP prefetch ring buffer + 1 MiB read-ahead chunks absorb high-bitrate 4K Wi-Fi spikes
        //  - Zero-copy MediaCodec direct rendering (--mediacodec-dr) with automatic SW FFmpeg fallback
        //  - All CPU cores (--avcodec-threads=0), fast bilinear swscale (--swscale-mode=0), --no-stats
        //  - When cap is active, ONLY skips loop filter on non-reference frames (=1) -> ZERO visual smearing/blocks!
        val netCacheMs = when {
            maxHeight in 1..720 -> 8000
            maxHeight > 720 -> 6000
            else -> 4000
        }
        val args = arrayListOf(
            "--network-caching=$netCacheMs",
            "--file-caching=2000",
            "--prefetch-buffer-size=32768",
            "--prefetch-read-size=1048576",
            "--http-reconnect",
            "--mediacodec-dr",
            "--drop-late-frames",
            "--skip-frames",
            "--avcodec-fast",
            "--avcodec-hurry-up",
            "--avcodec-threads=0",
            "--swscale-mode=0",
            "--no-stats",
            "--no-sub-autodetect-file",
            "--audio-time-stretch",
        )
        if (maxHeight > 0) {
            args.add("--preferred-resolution=$maxHeight")
            // 1 = Non-reference frames only (safe speedup with NO cumulative visual artifacts!)
            args.add("--avcodec-skiploopfilter=1")
        }
        if (forceSoftware) {
            args.add("--avcodec-hw=none")
        }

        val vlc = LibVLC(this, args)
        val mp = MediaPlayer(vlc)
        // Let VLCVideoLayout manage the SurfaceView size directly -> dead-center, zero stretching!
        mp.attachViews(videoLayout, null, true, false)
        mp.setAspectRatio(null)
        mp.setScale(0f)
        mp.setVideoScale(MediaPlayer.ScaleType.SURFACE_BEST_FIT)

        val uri = Uri.parse(streamUrl)
        val media = if (streamUrl.startsWith("content://")) {
            val pfd = contentResolver.openFileDescriptor(uri, "r")
            if (pfd != null) Media(vlc, pfd.fileDescriptor) else Media(vlc, uri)
        } else {
            Media(vlc, uri)
        }

        if (forceSoftware) {
            media.setHWDecoderEnabled(false, false)
        } else {
            media.setHWDecoderEnabled(true, false)
        }
        if (maxHeight > 0) {
            media.addOption(":adaptive-maxheight=$maxHeight")
            media.addOption(":preferred-resolution=$maxHeight")
        }

        try {
            val obj = JSONObject(headersJson)
            val ua = obj.optString("User-Agent", "")
            val ref = obj.optString("Referer", "")
            if (ua.isNotEmpty()) media.addOption(":http-user-agent=$ua")
            if (ref.isNotEmpty()) media.addOption(":http-referrer=$ref")
        } catch (_: Throwable) {}

        mp.setEventListener { ev ->
            runOnUiThread {
                when (ev.type) {
                    MediaPlayer.Event.Buffering -> {
                        val pct = ev.getBuffering().toInt()
                        if (pct < 100) {
                            statusBanner.text = "Buffering $pct%..."
                            statusBanner.visibility = View.VISIBLE
                        } else {
                            statusBanner.visibility = View.GONE
                        }
                    }
                    MediaPlayer.Event.Vout -> {
                        mp.setAspectRatio(null)
                        mp.setScale(0f)
                        val st = when (scaleIdx) {
                            1 -> MediaPlayer.ScaleType.SURFACE_FILL
                            2 -> MediaPlayer.ScaleType.SURFACE_16_9
                            else -> MediaPlayer.ScaleType.SURFACE_BEST_FIT
                        }
                        mp.setVideoScale(st)
                    }
                    MediaPlayer.Event.Playing -> {
                        statusBanner.visibility = View.GONE
                        errorBox.visibility = View.GONE
                        playPauseBtn.text = "Pause"
                        if (!seekApplied && startSecs > 2.0) {
                            seekApplied = true
                            mp.setTime((startSecs * 1000.0).toLong())
                        }
                    }
                    MediaPlayer.Event.Paused -> {
                        playPauseBtn.text = "Play"
                        reportProgress()
                    }
                    MediaPlayer.Event.TimeChanged -> {
                        statusBanner.visibility = View.GONE
                        val pos = mp.getTime()
                        val dur = mp.getLength()
                        if (dur > 0 && !isUserSeeking) {
                            timeTxt.text = "${fmtMs(pos)} / ${fmtMs(dur)}"
                            seekBar.progress = ((pos * 1000L) / dur).toInt().coerceIn(0, 1000)
                        }
                        val nowMs = System.currentTimeMillis()
                        if (nowMs - lastReportMs > 10_000L && pos > 5_000L) {
                            lastReportMs = nowMs
                            reportProgress()
                        }
                    }
                    MediaPlayer.Event.EndReached -> {
                        reportProgress()
                        playPauseBtn.text = "Play"
                    }
                    MediaPlayer.Event.EncounteredError -> {
                        if (!forceSoftware) {
                            forceSoftware = true
                            decBtn.text = "SW"
                            initAndPlay()
                        } else {
                            statusBanner.visibility = View.GONE
                            errorText.text = "LibVLC could not open this stream.\nTry another source or External Player."
                            errorBox.visibility = View.VISIBLE
                        }
                    }
                }
            }
        }

        mp.setMedia(media)
        media.release()
        mp.play()

        libVlc = vlc
        mediaPlayer = mp
    }

    private fun fmtMs(ms: Long): String {
        val total = (ms / 1000L).coerceAtLeast(0L)
        val h = total / 3600L
        val m = (total % 3600L) / 60L
        val s = total % 60L
        return if (h > 0) String.format("%d:%02d:%02d", h, m, s) else String.format("%02d:%02d", m, s)
    }

    private fun reportProgress() {
        val mp = mediaPlayer ?: return
        if (mediaKey.isEmpty() || !streamUrl.startsWith("http")) return
        val durMs = mp.getLength()
        if (durMs < 10_000L) return
        val posSecs = mp.getTime() / 1000.0
        val durSecs = durMs / 1000.0
        try {
            nativeSaveVideoProgress(mediaKey, mediaType, mediaTitle, epLabel, streamUrl, posSecs, durSecs)
        } catch (_: Throwable) {}
    }

    private fun hideSystemBars() {
        WindowCompat.setDecorFitsSystemWindows(window, false)
        val controller = WindowInsetsControllerCompat(window, window.decorView)
        controller.hide(WindowInsetsCompat.Type.systemBars())
        controller.systemBarsBehavior = WindowInsetsControllerCompat.BEHAVIOR_SHOW_TRANSIENT_BARS_BY_SWIPE
    }

    override fun onPause() {
        super.onPause()
        reportProgress()
        mediaPlayer?.pause()
    }

    override fun onDestroy() {
        handler.removeCallbacks(hideHudRunnable)
        reportProgress()
        releaseVlc()
        super.onDestroy()
    }
}
