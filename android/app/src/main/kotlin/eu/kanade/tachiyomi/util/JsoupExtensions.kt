@file:JvmName("JsoupExtensionsKt")
package eu.kanade.tachiyomi.util

import okhttp3.Response
import org.jsoup.Jsoup
import org.jsoup.nodes.Document

@JvmOverloads
fun Response.asJsoup(html: String? = null): Document {
    val bodyStr = html ?: body?.string().orEmpty()
    return Jsoup.parse(bodyStr, request.url.toString())
}
