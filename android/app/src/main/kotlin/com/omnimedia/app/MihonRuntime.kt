package com.omnimedia.app

import android.app.Application
import android.content.Context
import android.content.pm.PackageManager
import android.os.Build
import com.google.gson.Gson
import dalvik.system.PathClassLoader
import eu.kanade.tachiyomi.network.HttpException
import eu.kanade.tachiyomi.network.NetworkHelper
import eu.kanade.tachiyomi.source.CatalogueSource
import eu.kanade.tachiyomi.source.Source
import eu.kanade.tachiyomi.source.SourceFactory
import eu.kanade.tachiyomi.source.model.FilterList
import eu.kanade.tachiyomi.source.model.SChapter
import eu.kanade.tachiyomi.source.model.SManga
import eu.kanade.tachiyomi.source.online.HttpSource
import kotlinx.coroutines.runBlocking
import kotlinx.serialization.json.Json
import okhttp3.HttpUrl.Companion.toHttpUrlOrNull
import org.json.JSONArray
import org.json.JSONObject
import uy.kohesive.injekt.Injekt
import uy.kohesive.injekt.api.InjektModule
import uy.kohesive.injekt.api.InjektRegistrar
import uy.kohesive.injekt.api.addSingleton
import java.util.concurrent.ConcurrentHashMap

object MihonRuntime {

    data class LoadedSource(
        val key: String,
        val pkg: String,
        val displayName: String,
        val lang: String,
        val source: CatalogueSource,
    )

    @Volatile
    private var injektReady = false
    private var networkHelperRef: NetworkHelper? = null
    private val sourcesByKey = ConcurrentHashMap<String, LoadedSource>()
    private val orderedSources = mutableListOf<LoadedSource>()

    @Synchronized
    fun initInjekt(app: Application) {
        if (injektReady) return
        val netHelper = NetworkHelper(app, false)
        networkHelperRef = netHelper
        val json = Json {
            ignoreUnknownKeys = true
            explicitNulls = false
            isLenient = true
        }
        val gson = Gson()
        Injekt.importModule(object : InjektModule {
            override fun InjektRegistrar.registerInjectables() {
                addSingleton(app)
                addSingleton<Context>(app)
                addSingleton(netHelper)
                addSingleton(json)
                addSingleton(gson)
            }
        })
        injektReady = true
    }

    @Synchronized
    fun scanAndLoadExtensions(context: Context): String {
        sourcesByKey.clear()
        orderedSources.clear()

        val pm = context.packageManager
        val flags = PackageManager.GET_CONFIGURATIONS or PackageManager.GET_META_DATA
        @Suppress("DEPRECATION")
        val pkgs = try {
            if (Build.VERSION.SDK_INT >= 33) {
                pm.getInstalledPackages(PackageManager.PackageInfoFlags.of(flags.toLong()))
            } else {
                pm.getInstalledPackages(flags)
            }
        } catch (_: Throwable) {
            emptyList()
        }

        val arr = JSONArray()
        for (pkg in pkgs) {
            val hasFeature = pkg.reqFeatures?.any { it.name == "tachiyomi.extension" } == true
            val appInfo = pkg.applicationInfo ?: continue
            val meta = appInfo.metaData
            val classNamesRaw = meta?.getString("tachiyomi.extension.class")
            if (!hasFeature && classNamesRaw == null) continue

            val apkPath = appInfo.sourceDir ?: continue
            val pkgName = pkg.packageName
            val rawLabel = try { pm.getApplicationLabel(appInfo).toString() } catch (_: Throwable) { pkgName }
            val cleanLabel = rawLabel.removePrefix("Tachiyomi: ")
            val langGuess = pkgName.substringAfter("tachiyomi.extension.", "")
                .substringBefore(".", "en")
                .ifEmpty { "en" }

            var loadedCount = 0
            if (!classNamesRaw.isNullOrBlank()) {
                try {
                    val loader = PathClassLoader(apkPath, appInfo.nativeLibraryDir, context.classLoader)
                    val classList = classNamesRaw.split(";").map { it.trim() }.filter { it.isNotEmpty() }
                    for (cn in classList) {
                        val fullName = if (cn.startsWith(".")) pkgName + cn else cn
                        val cls = Class.forName(fullName, false, loader)
                        val instance = cls.getDeclaredConstructor().newInstance()
                        val created: List<Source> = when (instance) {
                            is Source -> listOf(instance)
                            is SourceFactory -> instance.createSources()
                            else -> emptyList()
                        }
                        for (src in created) {
                            if (src is CatalogueSource) {
                                val key = "mihon:${src.id}"
                                val disp = "${src.name} (${src.lang.uppercase()})"
                                val item = LoadedSource(key, pkgName, disp, src.lang, src)
                                if (sourcesByKey.putIfAbsent(key, item) == null) {
                                    orderedSources.add(item)
                                    loadedCount++
                                }
                            }
                        }
                    }
                } catch (_: Throwable) {}
            }

            arr.put(
                JSONObject().apply {
                    put("pkg", pkgName)
                    put("name", cleanLabel)
                    put("version", pkg.versionName ?: "1.0")
                    put("lang", langGuess)
                    put("loadedSources", loadedCount)
                }
            )
        }

        orderedSources.sortBy { it.displayName.lowercase() }
        return arr.toString()
    }

    fun listLoadedSourcesJson(): String {
        val arr = JSONArray()
        for (s in orderedSources) {
            arr.put(
                JSONObject().apply {
                    put("key", s.key)
                    put("pkg", s.pkg)
                    put("name", s.displayName)
                    put("lang", s.lang)
                }
            )
        }
        return arr.toString()
    }

    fun searchMangaJson(sourceKey: String, query: String, page: Int): String {
        val loaded = sourcesByKey[sourceKey] ?: return errJson("Source not loaded: $sourceKey")
        return try {
            val src = loaded.source
            val q = query.trim()
            val mp = runBlocking {
                if (q.isEmpty()) {
                    try {
                        val pop = src.getPopularManga(page)
                        if (pop.mangas.isNotEmpty() || !src.supportsLatest) pop else src.getLatestUpdates(page)
                    } catch (e: Throwable) {
                        if (src.supportsLatest) src.getLatestUpdates(page) else throw e
                    }
                } else {
                    val filters = try { src.getFilterList() } catch (_: Throwable) { FilterList() }
                    try {
                        src.getSearchManga(page, q, filters)
                    } catch (e: Throwable) {
                        // Retry with empty FilterList if custom filter serialization threw
                        if (filters.isNotEmpty()) src.getSearchManga(page, q, FilterList()) else throw e
                    }
                }
            }
            val arr = JSONArray()
            for (m in mp.mangas) {
                arr.put(
                    JSONObject().apply {
                        put("url", safeMangaUrl(m))
                        put("title", safeMangaTitle(m))
                        put("author", m.author ?: m.artist ?: loaded.displayName)
                        put("description", m.description ?: "")
                        put("cover", m.thumbnail_url ?: "")
                    }
                )
            }
            JSONObject().apply {
                put("ok", true)
                put("items", arr)
                put("headers", sourceHeadersJson(src))
            }.toString()
        } catch (t: Throwable) {
            errJson(friendlySourceError(t))
        }
    }

    fun fetchChaptersJson(sourceKey: String, mangaUrl: String, mangaTitle: String): String {
        val loaded = sourcesByKey[sourceKey] ?: return errJson("Source not loaded: $sourceKey")
        return try {
            val manga = SManga.create().apply {
                url = mangaUrl
                title = mangaTitle
            }
            val list = runBlocking { loaded.source.getChapterList(manga) }
            val arr = JSONArray()
            for ((idx, ch) in list.withIndex()) {
                val chNum = if (ch.chapter_number >= 0f) {
                    if (ch.chapter_number % 1.0f == 0f) ch.chapter_number.toInt().toString()
                    else ch.chapter_number.toString()
                } else {
                    (list.size - idx).toString()
                }
                arr.put(
                    JSONObject().apply {
                        put("url", safeChapterUrl(ch))
                        put("name", safeChapterName(ch))
                        put("num", chNum)
                        put("scanlator", ch.scanlator ?: "")
                    }
                )
            }
            JSONObject().apply {
                put("ok", true)
                put("chapters", arr)
            }.toString()
        } catch (t: Throwable) {
            errJson(friendlySourceError(t))
        }
    }

    /**
     * Exact Mihon pipeline: ONLY calls `getPageList(ch)` and returns immediately (~0.5s!).
     * Never blocks resolving `fetchImageUrl(page)` for 50+ pages upfront!
     */
    fun fetchPagesJson(sourceKey: String, chapterUrl: String): String {
        val loaded = sourcesByKey[sourceKey] ?: return errJson("Source not loaded: $sourceKey")
        return try {
            val ch = SChapter.create().apply {
                url = chapterUrl
                name = "Chapter"
            }
            val pages = runBlocking { loaded.source.getPageList(ch) }
            val items = JSONArray()
            for ((idx, p) in pages.withIndex()) {
                val pUrl = p.url
                val imgUrl = p.imageUrl ?: ""
                if (pUrl.isEmpty() && imgUrl.isEmpty()) continue
                items.put(
                    JSONObject().apply {
                        put("index", idx)
                        put("pageUrl", pUrl)
                        put("imageUrl", imgUrl)
                    }
                )
            }
            JSONObject().apply {
                put("ok", true)
                put("pages", items)
            }.toString()
        } catch (t: Throwable) {
            errJson(friendlySourceError(t))
        }
    }

    /**
     * Downloads a single manga page through the extension's own `HttpSource.client` + `imageRequest(page)`!
     *  - Lazily resolves `fetchImageUrl(page)` if `imageUrl` is blank
     *  - Automatically runs extension OkHttp interceptors (e.g. image grid descramblers, auth tokens, cookies)!
     */
    fun fetchPageImageBytes(sourceKey: String, index: Int, pageUrl: String, imageUrl: String): ByteArray? {
        val loaded = sourcesByKey[sourceKey] ?: return null
        val src = loaded.source as? HttpSource ?: return null
        return try {
            val page = eu.kanade.tachiyomi.source.model.Page(
                index = index,
                url = pageUrl,
                imageUrl = imageUrl.ifEmpty { null },
            )
            if (page.imageUrl.isNullOrEmpty() && page.url.isNotEmpty()) {
                @Suppress("DEPRECATION")
                val resolved = src.fetchImageUrl(page).toBlocking().first()
                if (resolved.isNotEmpty()) {
                    page.imageUrl = resolved
                }
            }
            if (page.imageUrl.isNullOrEmpty()) return null

            val req = src.imageRequest(page)
            src.client.newCall(req).execute().use { resp ->
                if (!resp.isSuccessful) return null
                val bytes = resp.body?.bytes()
                if (bytes != null && bytes.size > 32) bytes else null
            }
        } catch (_: Throwable) {
            null
        }
    }

    fun fetchCoverImageBytes(sourceKey: String, coverUrl: String): ByteArray? {
        if (!coverUrl.startsWith("http")) return null
        val loaded = sourcesByKey[sourceKey] ?: return null
        val src = loaded.source as? HttpSource ?: return null
        return try {
            val req = eu.kanade.tachiyomi.network.GET(coverUrl, src.headers)
            src.client.newCall(req).execute().use { resp ->
                if (!resp.isSuccessful) return null
                val bytes = resp.body?.bytes()
                if (bytes != null && bytes.size > 32) bytes else null
            }
        } catch (_: Throwable) {
            null
        }
    }

    private fun friendlySourceError(t: Throwable): String {
        val root = t.cause ?: t
        if (root is HttpException) {
            return when (root.code) {
                403, 503 -> "Site blocked by Cloudflare/anti-bot (HTTP ${root.code}) - try another APK source"
                404 -> "Source endpoint changed (HTTP 404) - update this extension APK"
                429 -> "Rate limited by site (HTTP 429) - wait a moment"
                else -> "Site returned HTTP ${root.code}"
            }
        }
        val msg = root.message ?: t.message ?: t.javaClass.simpleName
        return if (msg.contains("403") || msg.contains("503")) {
            "Cloudflare/anti-bot block ($msg) - try another APK source"
        } else {
            msg
        }
    }

    private fun sourceHeadersJson(src: CatalogueSource): JSONObject {
        val obj = JSONObject()
        if (src is HttpSource) {
            try {
                val h = src.headers
                for (i in 0 until h.size) {
                    obj.put(h.name(i), h.value(i))
                }
                if (!obj.has("Referer") && src.baseUrl.startsWith("http")) {
                    obj.put("Referer", "${src.baseUrl}/")
                }
                val httpUrl = src.baseUrl.toHttpUrlOrNull()
                if (httpUrl != null) {
                    val cookies = networkHelperRef?.cookieJar?.loadForRequest(httpUrl).orEmpty()
                    if (cookies.isNotEmpty()) {
                        obj.put("Cookie", cookies.joinToString("; ") { "${it.name}=${it.value}" })
                    }
                }
            } catch (_: Throwable) {}
        }
        return obj
    }

    private fun safeMangaUrl(m: SManga): String = try { m.url } catch (_: Throwable) { "" }
    private fun safeMangaTitle(m: SManga): String = try { m.title } catch (_: Throwable) { "Untitled" }
    private fun safeChapterUrl(c: SChapter): String = try { c.url } catch (_: Throwable) { "" }
    private fun safeChapterName(c: SChapter): String = try { c.name } catch (_: Throwable) { "Chapter" }

    private fun errJson(msg: String): String =
        JSONObject().apply {
            put("ok", false)
            put("error", msg)
        }.toString()
}
