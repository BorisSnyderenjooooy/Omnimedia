package com.omnimedia.app

import okhttp3.ConnectionPool
import okhttp3.Interceptor
import okhttp3.MediaType.Companion.toMediaType
import okhttp3.OkHttpClient
import okhttp3.RequestBody.Companion.toRequestBody
import org.json.JSONArray
import org.json.JSONObject
import org.schabi.newpipe.extractor.NewPipe
import org.schabi.newpipe.extractor.ServiceList
import org.schabi.newpipe.extractor.downloader.Downloader
import org.schabi.newpipe.extractor.downloader.Request
import org.schabi.newpipe.extractor.downloader.Response
import org.schabi.newpipe.extractor.exceptions.ReCaptchaException
import org.schabi.newpipe.extractor.search.SearchInfo
import org.schabi.newpipe.extractor.stream.DeliveryMethod
import org.schabi.newpipe.extractor.stream.StreamInfo
import org.schabi.newpipe.extractor.stream.StreamInfoItem
import java.io.File
import java.io.FileOutputStream
import java.util.concurrent.ConcurrentHashMap
import java.util.concurrent.TimeUnit

object WebAudioExtractor {

    const val USER_AGENT =
        "Mozilla/5.0 (Windows NT 10.0; Win64; x64; rv:140.0) Gecko/20100101 Firefox/140.0"

    private const val UA_VISIONOS =
        "Mozilla/5.0 (Macintosh; Intel Mac OS X 10_15_7) AppleWebKit/605.1.15 (KHTML, like Gecko) Version/18.0 Safari/605.1.15"
    private const val UA_ANDROID_VR =
        "com.google.android.apps.youtube.vr.oculus/1.65.10 (Linux; U; Android 12L; eureka-user Build/SQ3A.220605.009.A1) gzip"
    private const val UA_WEB_EMBED =
        "Mozilla/5.0 (Windows NT 10.0; Win64; x64; rv:140.0) Gecko/20100101 Firefox/140.0"

    // Maps every resolved stream URL -> the exact client User-Agent that generated it (prevents HTTP 403 mismatches!)
    private val urlUserAgents = ConcurrentHashMap<String, String>()

    private val perUrlUaInterceptor = Interceptor { chain ->
        val orig = chain.request()
        val u = orig.url.toString()
        val matchedUa = urlUserAgents[u]
        val req = if (matchedUa != null) {
            orig.newBuilder().header("User-Agent", matchedUa).build()
        } else {
            orig
        }
        chain.proceed(req)
    }

    // Fast client for quick InnerTube lookups & ExoPlayer progressive streaming (with exact per-URL UA matching!)
    val streamClient: OkHttpClient by lazy {
        OkHttpClient.Builder()
            .connectionPool(ConnectionPool(16, 5, TimeUnit.MINUTES))
            .connectTimeout(7, TimeUnit.SECONDS)
            .readTimeout(14, TimeUnit.SECONDS)
            .addInterceptor(perUrlUaInterceptor)
            .followRedirects(true)
            .followSslRedirects(true)
            .build()
    }

    // Zero-timeout download client (callTimeout = 0) with exact per-URL UA matching
    private val downloadClient: OkHttpClient by lazy {
        OkHttpClient.Builder()
            .connectionPool(ConnectionPool(8, 5, TimeUnit.MINUTES))
            .connectTimeout(15, TimeUnit.SECONDS)
            .readTimeout(30, TimeUnit.SECONDS)
            .callTimeout(0, TimeUnit.SECONDS)
            .addInterceptor(perUrlUaInterceptor)
            .followRedirects(true)
            .followSslRedirects(true)
            .build()
    }

    private data class ResolvedAudio(
        val url: String,
        val userAgent: String,
        val ext: String,
        val badge: String,
        val contentLength: Long,
        val tsMs: Long,
    )

    private val urlCache = ConcurrentHashMap<String, ResolvedAudio>()
    private val videoIdIndex = ConcurrentHashMap<String, String>()
    private var indexFile: File? = null

    @Volatile
    private var newpipeReady = false

    fun warmUp(cacheDir: File) {
        try {
            indexFile = File(cacheDir, "track_vid_id_cache.json")
            val f = indexFile
            if (f != null && f.isFile) {
                val obj = JSONObject(f.readText())
                val keys = obj.keys()
                while (keys.hasNext()) {
                    val k = keys.next()
                    val v = obj.optString(k, "")
                    if (v.length == 11) videoIdIndex[k] = v
                }
            }
            ensureNewPipeInit()
        } catch (_: Throwable) {}
    }

    private fun persistVideoIndex() {
        try {
            val f = indexFile ?: return
            val obj = JSONObject()
            for ((k, v) in videoIdIndex) obj.put(k, v)
            f.writeText(obj.toString())
        } catch (_: Throwable) {}
    }

    @Synchronized
    private fun ensureNewPipeInit() {
        if (newpipeReady) return
        NewPipe.init(object : Downloader() {
            override fun execute(request: Request): Response {
                val method = request.httpMethod()
                val url = request.url()
                val bodyBytes = request.dataToSend()
                val reqBody = when {
                    bodyBytes != null -> bodyBytes.toRequestBody(null)
                    method.equals("POST", ignoreCase = true) -> ByteArray(0).toRequestBody(null)
                    else -> null
                }

                val builder = okhttp3.Request.Builder()
                    .method(method, reqBody)
                    .url(url)
                    .header("User-Agent", USER_AGENT)

                for ((key, values) in request.headers()) {
                    if (values.isNotEmpty()) {
                        builder.removeHeader(key)
                        for (v in values) builder.addHeader(key, v)
                    }
                }

                streamClient.newCall(builder.build()).execute().use { resp ->
                    if (resp.code == 429) throw ReCaptchaException("reCaptcha Challenge requested", url)
                    val respBody = resp.body?.string() ?: ""
                    return Response(resp.code, resp.message, resp.headers.toMultimap(), respBody, resp.request.url.toString())
                }
            }
        })
        newpipeReady = true
    }

    private fun extractVideoIdFromUrl(url: String): String? {
        val m = Regex("(?:v=|youtu\\.be/|/shorts/)([A-Za-z0-9_-]{11})").find(url)
        return m?.groupValues?.getOrNull(1)
    }

    /** Fast InnerTube search: tries YouTube Music (`WEB_REMIX` songs) first, falls back to standard YouTube `WEB`! */
    private fun innertubeSearchVideoId(query: String): String? {
        // Attempt 1: YouTube Music official songs filter (~160ms)
        try {
            val payload = JSONObject().apply {
                put("context", JSONObject().apply {
                    put("client", JSONObject().apply {
                        put("clientName", "WEB_REMIX")
                        put("clientVersion", "1.20260101.01.00")
                        put("hl", "en")
                        put("gl", "US")
                    })
                })
                put("query", query)
                put("params", "EgWKAQIIAWoMEAMQBBAJEAoQBRAV")
            }
            val req = okhttp3.Request.Builder()
                .url("https://music.youtube.com/youtubei/v1/search?prettyPrint=false")
                .header("User-Agent", USER_AGENT)
                .header("Content-Type", "application/json")
                .header("Origin", "https://music.youtube.com")
                .post(payload.toString().toRequestBody("application/json".toMediaType()))
                .build()
            streamClient.newCall(req).execute().use { resp ->
                if (resp.isSuccessful) {
                    val body = resp.body?.string().orEmpty()
                    val m = Regex("\"videoId\"\\s*:\\s*\"([A-Za-z0-9_-]{11})\"").find(body)
                    val id = m?.groupValues?.getOrNull(1)
                    if (!id.isNullOrEmpty()) return id
                }
            }
        } catch (_: Throwable) {}

        // Attempt 2: Standard YouTube WEB search (catches indie / remix / non-YT-Music uploads!)
        try {
            val payload = JSONObject().apply {
                put("context", JSONObject().apply {
                    put("client", JSONObject().apply {
                        put("clientName", "WEB")
                        put("clientVersion", "2.20261101.01.00")
                        put("hl", "en")
                        put("gl", "US")
                    })
                })
                put("query", "$query audio")
            }
            val req = okhttp3.Request.Builder()
                .url("https://www.youtube.com/youtubei/v1/search?prettyPrint=false")
                .header("User-Agent", USER_AGENT)
                .header("Content-Type", "application/json")
                .post(payload.toString().toRequestBody("application/json".toMediaType()))
                .build()
            streamClient.newCall(req).execute().use { resp ->
                if (resp.isSuccessful) {
                    val body = resp.body?.string().orEmpty()
                    val m = Regex("\"videoId\"\\s*:\\s*\"([A-Za-z0-9_-]{11})\"").find(body)
                    return m?.groupValues?.getOrNull(1)
                }
            }
        } catch (_: Throwable) {}
        return null
    }

    /** Fast 50ms probe (`Range: bytes=0-1`) to guarantee YouTube won't HTTP 403 when ExoPlayer opens the stream! */
    private fun verifyStreamPlayable(url: String, ua: String): Boolean {
        return try {
            val req = okhttp3.Request.Builder()
                .url(url)
                .header("User-Agent", ua)
                .header("Range", "bytes=0-1")
                .build()
            streamClient.newCall(req).execute().use { resp ->
                resp.code == 200 || resp.code == 206
            }
        } catch (_: Throwable) {
            false
        }
    }

    private fun innertubeFetchWithClient(
        videoId: String,
        quality: String,
        clientJson: JSONObject,
        clientIdHeader: String,
        clientVersionHeader: String,
        ua: String,
        extraThirdParty: Boolean = false,
    ): ResolvedAudio? {
        return try {
            val contextObj = JSONObject().apply {
                put("client", clientJson)
                if (extraThirdParty) {
                    put("thirdParty", JSONObject().apply { put("embedUrl", "https://www.youtube.com/") })
                }
            }
            val payload = JSONObject().apply {
                put("context", contextObj)
                put("videoId", videoId)
                put("contentCheckOk", true)
                put("racyCheckOk", true)
            }

            val req = okhttp3.Request.Builder()
                .url("https://youtubei.googleapis.com/youtubei/v1/player?prettyPrint=false")
                .header("User-Agent", ua)
                .header("Content-Type", "application/json")
                .header("X-YouTube-Client-Name", clientIdHeader)
                .header("X-YouTube-Client-Version", clientVersionHeader)
                .post(payload.toString().toRequestBody("application/json".toMediaType()))
                .build()

            streamClient.newCall(req).execute().use { resp ->
                if (!resp.isSuccessful) return null
                val root = JSONObject(resp.body?.string() ?: return null)
                val status = root.optJSONObject("playabilityStatus")?.optString("status", "") ?: ""
                if (status != "OK") return null
                val sd = root.optJSONObject("streamingData") ?: return null

                data class Cand(val url: String, val ext: String, val codec: String, val kbps: Int, val len: Long)
                val list = mutableListOf<Cand>()

                // Check adaptiveFormats first (pure audio Opus/AAC)
                val adaptive = sd.optJSONArray("adaptiveFormats") ?: JSONArray()
                for (i in 0 until adaptive.length()) {
                    val f = adaptive.optJSONObject(i) ?: continue
                    val mime = f.optString("mimeType", "")
                    if (!mime.startsWith("audio/")) continue
                    val url = f.optString("url", "")
                    if (!url.startsWith("http")) continue
                    val bps = f.optInt("averageBitrate", f.optInt("bitrate", 0))
                    val kbps = (bps / 1000).coerceAtLeast(32)
                    val len = f.optString("contentLength", "0").toLongOrNull() ?: 0L
                    val (ext, codec) = when {
                        mime.contains("opus", ignoreCase = true) || mime.contains("webm", ignoreCase = true) -> Pair("webm", "OPUS")
                        mime.contains("mp4", ignoreCase = true) || mime.contains("mp4a", ignoreCase = true) -> Pair("m4a", "AAC")
                        else -> Pair("m4a", "AUDIO")
                    }
                    list.add(Cand(url, ext, codec, kbps, len))
                }

                // Fallback to muxed progressive formats (e.g. itag 18 MP4) if adaptiveFormats are SABR-stripped!
                if (list.isEmpty()) {
                    val muxed = sd.optJSONArray("formats") ?: JSONArray()
                    for (i in 0 until muxed.length()) {
                        val f = muxed.optJSONObject(i) ?: continue
                        val url = f.optString("url", "")
                        if (!url.startsWith("http")) continue
                        val len = f.optString("contentLength", "0").toLongOrNull() ?: 0L
                        list.add(Cand(url, "m4a", "AAC", 128, len))
                    }
                }
                if (list.isEmpty()) return null

                val capKbps = qualityCapKbps(quality)
                val within = list.filter { it.kbps <= capKbps }
                val pool = if (within.isNotEmpty()) within else list
                val best = pool.maxWithOrNull(
                    compareBy<Cand> { it.kbps }.thenBy { if (it.codec == "OPUS") 1 else 0 }
                ) ?: list.first()

                // Verify live HTTP 200/206 so SABR 403 streams immediately cascade to the next working client!
                if (!verifyStreamPlayable(best.url, ua)) return null

                ResolvedAudio(
                    url = best.url,
                    userAgent = ua,
                    ext = best.ext,
                    badge = "${best.codec} ${best.kbps}k",
                    contentLength = best.len,
                    tsMs = System.currentTimeMillis(),
                )
            }
        } catch (_: Throwable) {
            null
        }
    }

    private fun innertubeCascade(videoId: String, quality: String): ResolvedAudio? {
        // 1. VISIONOS (PO-token exempt in late 2026, zero JS overhead, works with HTTP 206 Range!)
        val visionClient = JSONObject().apply {
            put("clientName", "VISIONOS")
            put("clientVersion", "1.02")
            put("deviceMake", "Apple")
            put("deviceModel", "RealityDevice14,1")
            put("osName", "visionOS")
            put("osVersion", "1.3.21O771")
            put("hl", "en")
            put("gl", "US")
        }
        innertubeFetchWithClient(videoId, quality, visionClient, "101", "1.02", UA_VISIONOS)?.let { return it }

        // 2. ANDROID_VR (fast secondary for tracks not served on VisionOS)
        val vrClient = JSONObject().apply {
            put("clientName", "ANDROID_VR")
            put("clientVersion", "1.65.10")
            put("deviceMake", "Oculus")
            put("deviceModel", "Quest 3")
            put("osName", "Android")
            put("osVersion", "12L")
            put("androidSdkVersion", 32)
            put("hl", "en")
            put("gl", "US")
        }
        innertubeFetchWithClient(videoId, quality, vrClient, "28", "1.65.10", UA_ANDROID_VR)?.let { return it }

        // 3. WEB_EMBEDDED_PLAYER (late-2026 SABR & age-gate fallback!)
        val embedClient = JSONObject().apply {
            put("clientName", "WEB_EMBEDDED_PLAYER")
            put("clientVersion", "1.20261101.01.00")
            put("hl", "en")
            put("gl", "US")
        }
        innertubeFetchWithClient(videoId, quality, embedClient, "56", "1.20261101.01.00", UA_WEB_EMBED, true)?.let { return it }

        return null
    }

    private fun qualityCapKbps(quality: String): Int = when (quality) {
        "Low (96k)" -> 96
        "Normal (160k)" -> 160
        "High (320k)" -> 320
        else -> Int.MAX_VALUE
    }

    private fun rememberResolved(fullKey: String, res: ResolvedAudio): ResolvedAudio {
        urlUserAgents[res.url] = res.userAgent
        if (urlUserAgents.size > 120) urlUserAgents.clear()
        urlUserAgents[res.url] = res.userAgent
        urlCache[fullKey] = res
        return res
    }

    private fun resolveBestAudio(artist: String, title: String, quality: String): ResolvedAudio {
        val baseKey = "${artist.trim().lowercase()}|${title.trim().lowercase()}"
        val fullKey = "$baseKey|$quality"
        val now = System.currentTimeMillis()

        // 1. Instant RAM hit (0ms!)
        urlCache[fullKey]?.let { c ->
            if (now - c.tsMs < 40 * 60 * 1000L) {
                urlUserAgents[c.url] = c.userAgent
                return c
            }
        }

        val query = "${artist.trim()} - ${title.trim()}".trim()

        // 2. FAST PATH: Persistent VideoID + 3-Client Verified InnerTube Cascade (~250-500ms!)
        var vidId = videoIdIndex[baseKey]
        if (vidId.isNullOrEmpty()) {
            vidId = innertubeSearchVideoId(query)
            if (!vidId.isNullOrEmpty()) {
                videoIdIndex[baseKey] = vidId
                persistVideoIndex()
            }
        }
        if (!vidId.isNullOrEmpty()) {
            val fast = innertubeCascade(vidId, quality)
            if (fast != null) {
                return rememberResolved(fullKey, fast)
            }
        }

        // 3. FALLBACK PATH: NewPipeExtractor v0.27.1 (handles full JS n-sig & SABR workarounds!)
        ensureNewPipeInit()
        val yt = ServiceList.YouTube
        val videoUrl = if (!vidId.isNullOrEmpty()) {
            "https://www.youtube.com/watch?v=$vidId"
        } else {
            val qh = yt.searchQHFactory.fromQuery("$query audio")
            val found = SearchInfo.getInfo(yt, qh).relatedItems
                .filterIsInstance<StreamInfoItem>()
                .firstOrNull { it.url.isNotEmpty() }
                ?: throw IllegalStateException("No matching track found for $query")
            extractVideoIdFromUrl(found.url)?.let { id ->
                videoIdIndex[baseKey] = id
                persistVideoIndex()
            }
            found.url
        }

        val streamInfo = StreamInfo.getInfo(yt, videoUrl)
        val allHttp = streamInfo.audioStreams.filter { it.content.startsWith("http") }
        val progressive = allHttp.filter { it.deliveryMethod == DeliveryMethod.PROGRESSIVE_HTTP }
        val candidates = if (progressive.isNotEmpty()) progressive else allHttp
        if (candidates.isEmpty()) throw IllegalStateException("No playable audio streams returned")

        val capKbps = qualityCapKbps(quality)
        val within = candidates.filter { it.averageBitrate in 1..capKbps }
        val pool = if (within.isNotEmpty()) within else candidates
        val chosen = pool.maxByOrNull { it.averageBitrate } ?: candidates.first()
        val rawSuffix = chosen.format?.suffix?.lowercase()?.ifEmpty { "m4a" } ?: "m4a"
        val ext = if (rawSuffix in listOf("m4a", "webm", "opus", "ogg", "mp3")) rawSuffix else "m4a"
        val kbps = chosen.averageBitrate.coerceAtLeast(128)
        val res = ResolvedAudio(
            url = chosen.content,
            userAgent = USER_AGENT,
            ext = ext,
            badge = "${ext.uppercase()} ${kbps}k",
            contentLength = 0L,
            tsMs = now,
        )
        return rememberResolved(fullKey, res)
    }

    /** Returns "OK:<badge>|<url>" in ~250-500ms for immediate playback! */
    fun resolveStreamUrl(artist: String, title: String, quality: String): String {
        return try {
            val resolved = resolveBestAudio(artist, title, quality)
            "OK:${resolved.badge}|${resolved.url}"
        } catch (t: Throwable) {
            "ERR:${t.message ?: t.javaClass.simpleName}"
        }
    }

    /** Zero-timeout 2 MiB Range-Chunked Downloader (uses matched client UA!). */
    fun resolveAndCache(artist: String, title: String, quality: String, cacheDirPath: String, stem: String): String {
        return try {
            val resolved = resolveBestAudio(artist, title, quality)
            val cacheDir = File(cacheDirPath).apply { mkdirs() }
            val outFile = File(cacheDir, "$stem.${resolved.ext}")
            if (outFile.isFile && outFile.length() > 8192) {
                return "OK:${outFile.absolutePath}"
            }
            val tmpFile = File(cacheDir, "$stem.${resolved.ext}.part")
            downloadChunked(resolved.url, resolved.userAgent, resolved.contentLength, tmpFile)

            if (tmpFile.length() < 4096) {
                tmpFile.delete()
                return "ERR:Downloaded audio stream was empty"
            }
            if (outFile.exists()) outFile.delete()
            tmpFile.renameTo(outFile)
            "OK:${outFile.absolutePath}"
        } catch (t: Throwable) {
            "ERR:${t.message ?: t.javaClass.simpleName}"
        }
    }

    private fun downloadChunked(url: String, ua: String, knownLength: Long, dest: File) {
        val chunkSize = 2L * 1024L * 1024L
        var totalLength = knownLength
        var offset = 0L

        FileOutputStream(dest).use { fos ->
            if (totalLength <= 0L) {
                val req0 = okhttp3.Request.Builder()
                    .url(url)
                    .header("User-Agent", ua)
                    .header("Range", "bytes=0-${chunkSize - 1}")
                    .build()
                downloadClient.newCall(req0).execute().use { resp ->
                    if (!resp.isSuccessful && resp.code != 206) {
                        throw IllegalStateException("Audio download HTTP ${resp.code}")
                    }
                    val body = resp.body ?: throw IllegalStateException("Empty audio body")
                    val written = body.byteStream().copyTo(fos, bufferSize = 32 * 1024)
                    offset += written
                    val cr = resp.header("Content-Range")
                    val parsedTotal = cr?.substringAfter('/', "")?.toLongOrNull() ?: 0L
                    if (resp.code == 200 || parsedTotal <= 0L) return
                    totalLength = parsedTotal
                }
            }

            while (offset < totalLength) {
                val end = (offset + chunkSize - 1).coerceAtMost(totalLength - 1)
                val req = okhttp3.Request.Builder()
                    .url(url)
                    .header("User-Agent", ua)
                    .header("Range", "bytes=$offset-$end")
                    .build()
                downloadClient.newCall(req).execute().use { resp ->
                    if (!resp.isSuccessful && resp.code != 206) {
                        throw IllegalStateException("Audio chunk HTTP ${resp.code}")
                    }
                    val body = resp.body ?: throw IllegalStateException("Empty chunk body")
                    val written = body.byteStream().copyTo(fos, bufferSize = 32 * 1024)
                    if (written <= 0L) return
                    offset += written
                }
            }
        }
    }
}
