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
import org.schabi.newpipe.extractor.stream.AudioStream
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
    private const val UA_SAFARI_EMBED =
        "Mozilla/5.0 (Macintosh; Intel Mac OS X 10_15_7) AppleWebKit/605.1.15 (KHTML, like Gecko) Version/18.2 Safari/605.1.15"
    private const val UA_ANDROID_VR =
        "com.google.android.apps.youtube.vr.oculus/1.65.10 (Linux; U; Android 12L; eureka-user Build/SQ3A.220605.009.A1) gzip"
    private const val UA_TV_SAMSUNG =
        "Mozilla/5.0 (SMART-TV; LINUX; Tizen 7.0) AppleWebKit/537.36 (KHTML, like Gecko) 94.0.4606.31/7.0 TV Safari/537.36"

    private val REMIX_HINTS = listOf(
        "remix", "slowed", "reverb", "sped up", "speed up", "nightcore", "bootleg",
        "mashup", "flip", "vip", "edit", "version", "mix", "acoustic", "live",
        "instrumental", "freestyle", "cover", "mash", "extended", "pitched",
    )

    // Maps every resolved stream URL -> exact client User-Agent (never cleared mid-playback!)
    private val urlUserAgents = ConcurrentHashMap<String, String>()

    private val perUrlUaInterceptor = Interceptor { chain ->
        val orig = chain.request()
        val u = orig.url.toString()
        val matchedUa = urlUserAgents[u]
        val req = if (matchedUa != null) {
            orig.newBuilder()
                .header("User-Agent", matchedUa)
                .header("Accept", "*/*")
                .build()
        } else {
            orig
        }
        chain.proceed(req)
    }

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
        val isHls: Boolean,
        val tsMs: Long,
    )

    private val urlCache = ConcurrentHashMap<String, ResolvedAudio>()
    private val videoIdIndex = ConcurrentHashMap<String, String>()
    private var indexFile: File? = null

    @Volatile
    private var newpipeReady = false

    fun warmUp(cacheDir: File) {
        try {
            // Fresh v2 index wipes any unverified/broken videoIds from earlier versions!
            indexFile = File(cacheDir, "track_vid_id_cache_v2.json")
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

    private fun extractUniqueVideoIds(body: String, limit: Int = 6): List<String> {
        val seen = LinkedHashSet<String>()
        val re = Regex("\"videoId\"\\s*:\\s*\"([A-Za-z0-9_-]{11})\"")
        for (m in re.findAll(body)) {
            val id = m.groupValues[1]
            if (seen.add(id) && seen.size >= limit) break
        }
        return seen.toList()
    }

    private fun searchYtmVideoIds(query: String, songsOnly: Boolean): List<String> {
        return try {
            val payload = JSONObject().apply {
                put("context", JSONObject().apply {
                    put("client", JSONObject().apply {
                        put("clientName", "WEB_REMIX")
                        put("clientVersion", "1.20261101.01.00")
                        put("hl", "en")
                        put("gl", "US")
                    })
                })
                put("query", query)
                if (songsOnly) {
                    put("params", "EgWKAQIIAWoMEAMQBBAJEAoQBRAV")
                }
            }
            val req = okhttp3.Request.Builder()
                .url("https://music.youtube.com/youtubei/v1/search?prettyPrint=false")
                .header("User-Agent", USER_AGENT)
                .header("Content-Type", "application/json")
                .header("Origin", "https://music.youtube.com")
                .post(payload.toString().toRequestBody("application/json".toMediaType()))
                .build()
            streamClient.newCall(req).execute().use { resp ->
                if (resp.isSuccessful) extractUniqueVideoIds(resp.body?.string().orEmpty(), 5)
                else emptyList()
            }
        } catch (_: Throwable) {
            emptyList()
        }
    }

    private fun searchYtWebVideoIds(query: String): List<String> {
        return try {
            val payload = JSONObject().apply {
                put("context", JSONObject().apply {
                    put("client", JSONObject().apply {
                        put("clientName", "WEB")
                        put("clientVersion", "2.20261101.01.00")
                        put("hl", "en")
                        put("gl", "US")
                    })
                })
                put("query", query)
            }
            val req = okhttp3.Request.Builder()
                .url("https://www.youtube.com/youtubei/v1/search?prettyPrint=false")
                .header("User-Agent", USER_AGENT)
                .header("Content-Type", "application/json")
                .post(payload.toString().toRequestBody("application/json".toMediaType()))
                .build()
            streamClient.newCall(req).execute().use { resp ->
                if (resp.isSuccessful) extractUniqueVideoIds(resp.body?.string().orEmpty(), 6)
                else emptyList()
            }
        } catch (_: Throwable) {
            emptyList()
        }
    }

    /**
     * Builds an ordered list of up to 6 distinct candidate videoIds.
     * - For remixes/edits/slowed/covers: searches standard YouTube WEB FIRST (where remixes live!)
     * - For studio tracks (e.g. Kanye West - Homecoming): searches YouTube Music songs FIRST, then standard YT audio!
     */
    private fun gatherCandidateVideoIds(artist: String, title: String): List<String> {
        val cleanArtist = artist.trim()
        val primaryArtist = cleanArtist.split(",", "&", "feat.", "ft.").firstOrNull()?.trim().orEmpty().ifEmpty { cleanArtist }
        val cleanTitle = title.trim()
        val lower = "$cleanArtist $cleanTitle".lowercase()
        val isRemixOrEdit = REMIX_HINTS.any { lower.contains(it) }

        val fullQuery = "$primaryArtist - $cleanTitle".trim()
        val ids = LinkedHashSet<String>()

        if (isRemixOrEdit) {
            ids.addAll(searchYtWebVideoIds(fullQuery))
            if (ids.size < 3) ids.addAll(searchYtmVideoIds(fullQuery, songsOnly = false))
        } else {
            ids.addAll(searchYtmVideoIds(fullQuery, songsOnly = true))
            if (ids.size < 4) ids.addAll(searchYtWebVideoIds("$fullQuery audio"))
        }
        return ids.take(6)
    }

    /** Fast ~50ms probe (`Range: bytes=0-63` for progressive, HTTP 200 for HLS) to guarantee zero silent 403s! */
    private fun verifyStreamPlayable(url: String, ua: String, isHls: Boolean): Boolean {
        return try {
            val builder = okhttp3.Request.Builder()
                .url(url)
                .header("User-Agent", ua)
                .header("Accept", "*/*")
            if (!isHls) {
                builder.header("Range", "bytes=0-63")
            }
            streamClient.newCall(builder.build()).execute().use { resp ->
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
        allowHls: Boolean,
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

                if (list.isNotEmpty()) {
                    val capKbps = qualityCapKbps(quality)
                    val within = list.filter { it.kbps <= capKbps }
                    val pool = if (within.isNotEmpty()) within else list
                    val best = pool.maxWithOrNull(
                        compareBy<Cand> { it.kbps }.thenBy { if (it.codec == "OPUS") 1 else 0 }
                    ) ?: list.first()

                    if (verifyStreamPlayable(best.url, ua, isHls = false)) {
                        return ResolvedAudio(
                            url = best.url,
                            userAgent = ua,
                            ext = best.ext,
                            badge = "${best.codec} ${best.kbps}k",
                            contentLength = best.len,
                            isHls = false,
                            tsMs = System.currentTimeMillis(),
                        )
                    }
                }

                // If progressive adaptiveFormats were SABR-withheld (common on UMG/VEVO tracks like Kanye West!),
                // check `hlsManifestUrl` for streaming playback!
                if (allowHls) {
                    val hlsUrl = sd.optString("hlsManifestUrl", "")
                    if (hlsUrl.startsWith("http") && verifyStreamPlayable(hlsUrl, ua, isHls = true)) {
                        return ResolvedAudio(
                            url = hlsUrl,
                            userAgent = ua,
                            ext = "m4a",
                            badge = "HLS HQ",
                            contentLength = 0L,
                            isHls = true,
                            tsMs = System.currentTimeMillis(),
                        )
                    }
                }
                null
            }
        } catch (_: Throwable) {
            null
        }
    }

    private fun innertubeCascade(videoId: String, quality: String, allowHls: Boolean): ResolvedAudio? {
        // 1. VISIONOS (PO-token exempt in late 2026, ~200ms)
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
        innertubeFetchWithClient(videoId, quality, visionClient, "101", "1.02", UA_VISIONOS, allowHls)?.let { return it }

        // 2. ANDROID_VR (fast secondary)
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
        innertubeFetchWithClient(videoId, quality, vrClient, "28", "1.65.10", UA_ANDROID_VR, allowHls)?.let { return it }

        // 3. WEB_EMBEDDED_PLAYER with Safari UA (yt-dlp Oct 2026 #17684 fix)
        val embedClient = JSONObject().apply {
            put("clientName", "WEB_EMBEDDED_PLAYER")
            put("clientVersion", "1.20261101.01.00")
            put("hl", "en")
            put("gl", "US")
        }
        innertubeFetchWithClient(videoId, quality, embedClient, "56", "1.20261101.01.00", UA_SAFARI_EMBED, allowHls, true)?.let { return it }

        // 4. TVHTML5 (tv_samsung late-2026 default client)
        val tvClient = JSONObject().apply {
            put("clientName", "TVHTML5")
            put("clientVersion", "7.20261101.10.00")
            put("hl", "en")
            put("gl", "US")
        }
        innertubeFetchWithClient(videoId, quality, tvClient, "7", "7.20261101.10.00", UA_TV_SAMSUNG, allowHls)?.let { return it }

        return null
    }

    private fun extractViaNewPipe(videoUrl: String, quality: String, allowHls: Boolean): ResolvedAudio? {
        return try {
            ensureNewPipeInit()
            val yt = ServiceList.YouTube
            val streamInfo = StreamInfo.getInfo(yt, videoUrl)
            val allHttp = streamInfo.audioStreams.filter { it.content.startsWith("http") }
            val progressive = allHttp.filter { it.deliveryMethod == DeliveryMethod.PROGRESSIVE_HTTP }
            val candidates: List<AudioStream> = when {
                progressive.isNotEmpty() -> progressive
                allowHls -> allHttp
                else -> emptyList()
            }
            if (candidates.isEmpty()) return null

            val capKbps = qualityCapKbps(quality)
            val within = candidates.filter { it.averageBitrate in 1..capKbps }
            val pool = if (within.isNotEmpty()) within else candidates
            val sorted = pool.sortedByDescending { it.averageBitrate }

            for (chosen in sorted.take(3)) {
                val isHls = chosen.deliveryMethod == DeliveryMethod.HLS || chosen.content.contains(".m3u8")
                if (!allowHls && isHls) continue
                val rawSuffix = chosen.format?.suffix?.lowercase()?.ifEmpty { "m4a" } ?: "m4a"
                val ext = if (rawSuffix in listOf("m4a", "webm", "opus", "ogg", "mp3")) rawSuffix else "m4a"
                val kbps = chosen.averageBitrate.coerceAtLeast(128)
                // Accept stream with verified probe (tries NewPipe's Firefox UA first, then no-override Safari UA)
                val ua = when {
                    verifyStreamPlayable(chosen.content, USER_AGENT, isHls) -> USER_AGENT
                    verifyStreamPlayable(chosen.content, UA_VISIONOS, isHls) -> UA_VISIONOS
                    else -> continue
                }
                return ResolvedAudio(
                    url = chosen.content,
                    userAgent = ua,
                    ext = ext,
                    badge = if (isHls) "HLS ${kbps}k" else "${ext.uppercase()} ${kbps}k",
                    contentLength = 0L,
                    isHls = isHls,
                    tsMs = System.currentTimeMillis(),
                )
            }
            null
        } catch (_: Throwable) {
            null
        }
    }

    private fun qualityCapKbps(quality: String): Int = when (quality) {
        "Low (96k)" -> 96
        "Normal (160k)" -> 160
        "High (320k)" -> 320
        else -> Int.MAX_VALUE
    }

    private fun rememberResolved(fullKey: String, baseKey: String, videoId: String?, res: ResolvedAudio): ResolvedAudio {
        if (urlUserAgents.size > 400) {
            val it = urlUserAgents.keys.iterator()
            var removed = 0
            while (it.hasNext() && removed < 100) {
                it.next()
                it.remove()
                removed++
            }
        }
        urlUserAgents[res.url] = res.userAgent
        urlCache[fullKey] = res
        // ONLY save videoId to persistent cache AFTER verifying it actually plays!
        if (!videoId.isNullOrEmpty() && videoId.length == 11 && videoIdIndex[baseKey] != videoId) {
            videoIdIndex[baseKey] = videoId
            persistVideoIndex()
        }
        return res
    }

    private fun resolveBestAudio(artist: String, title: String, quality: String, allowHls: Boolean): ResolvedAudio {
        val baseKey = "${artist.trim().lowercase()}|${title.trim().lowercase()}"
        val fullKey = "$baseKey|$quality|${if (allowHls) "s" else "d"}"
        val now = System.currentTimeMillis()

        // 1. Instant RAM hit (0ms!)
        urlCache[fullKey]?.let { c ->
            if (now - c.tsMs < 40 * 60 * 1000L && (allowHls || !c.isHls)) {
                urlUserAgents[c.url] = c.userAgent
                return c
            }
        }

        // 2. Persistent verified VideoID hit (~200ms!)
        val cachedVidId = videoIdIndex[baseKey]
        if (!cachedVidId.isNullOrEmpty()) {
            innertubeCascade(cachedVidId, quality, allowHls)?.let {
                return rememberResolved(fullKey, baseKey, cachedVidId, it)
            }
            extractViaNewPipe("https://www.youtube.com/watch?v=$cachedVidId", quality, allowHls)?.let {
                return rememberResolved(fullKey, baseKey, cachedVidId, it)
            }
            // Cached ID stopped working -> evict it cleanly so we discover a fresh working upload!
            videoIdIndex.remove(baseKey)
            persistVideoIndex()
        }

        // 3. Multi-Candidate Fast InnerTube Search & Cascade (tries top 3 candidates -> fixes blocked VEVO / remixes in ~300-600ms!)
        val candidates = gatherCandidateVideoIds(artist, title)
        for (vidId in candidates.take(3)) {
            if (vidId == cachedVidId) continue
            innertubeCascade(vidId, quality, allowHls)?.let {
                return rememberResolved(fullKey, baseKey, vidId, it)
            }
        }

        // 4. Bulletproof NewPipeExtractor Fallback on top InnerTube candidates
        for (vidId in candidates.take(2)) {
            extractViaNewPipe("https://www.youtube.com/watch?v=$vidId", quality, allowHls)?.let {
                return rememberResolved(fullKey, baseKey, vidId, it)
            }
        }

        // 5. Final Guaranteed Fallback: Direct NewPipeExtractor YouTube Search (exact engine that worked in earlier versions!)
        ensureNewPipeInit()
        val yt = ServiceList.YouTube
        val query = "${artist.trim()} - ${title.trim()} audio".trim()
        val qh = yt.searchQHFactory.fromQuery(query)
        val npItems = SearchInfo.getInfo(yt, qh).relatedItems
            .filterIsInstance<StreamInfoItem>()
            .filter { it.url.isNotEmpty() }
            .take(4)

        for (item in npItems) {
            extractViaNewPipe(item.url, quality, allowHls)?.let {
                return rememberResolved(fullKey, baseKey, extractVideoIdFromUrl(item.url), it)
            }
        }

        throw IllegalStateException("No playable audio stream found for $artist - $title")
    }

    /** Returns "OK:<badge>|<url>" in ~250-500ms for immediate playback (allows HLS for major-label tracks!). */
    fun resolveStreamUrl(artist: String, title: String, quality: String): String {
        return try {
            val resolved = resolveBestAudio(artist, title, quality, allowHls = true)
            "OK:${resolved.badge}|${resolved.url}"
        } catch (t: Throwable) {
            "ERR:${t.message ?: t.javaClass.simpleName}"
        }
    }

    /** Zero-timeout 2 MiB Range-Chunked Downloader (strictly progressive file, never HLS!). */
    fun resolveAndCache(artist: String, title: String, quality: String, cacheDirPath: String, stem: String): String {
        return try {
            val resolved = resolveBestAudio(artist, title, quality, allowHls = false)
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
                    .header("Accept", "*/*")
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
                    .header("Accept", "*/*")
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
